//! The program's own table of one request's body streams.
//!
//! An Application's code runs in an engine process of its own (ADR 0024):
//! a body crosses the channel as messages, and what the program holds is
//! only its side of each body. The streams it feeds (a file a get opened, an
//! outbound call's answer, the request's own body from Ingress) and the ones
//! it drains (a put's or a call's body the code made, whose bytes the
//! engine process sends) are here, by the number the protocol names them
//! with (`boundary::BodyDescription::program_stream`). The engine process
//! keeps the runtime's table of the guest's own streams; nothing of it is
//! here: no guest reads, no wakers of an isolate, no pre-check or
//! reservation of a call, no pump of a body into an isolate.
//!
//! What a stream's chunk is, is the protocol's [`BodyMessage`]: a piece, the
//! end, or a failure with the words a reader is told.
//!
//! Bounds (chosen by the agent, each above what a request can reach before
//! a bound of its own refuses it first: 16 files open at once,
//! "Storage: Bounds"; the calls a request has not had answered; the streams
//! the engine lets the code make):
//! - a stream holds up to [`QUEUE`] + 1 messages. The extra place lets an
//!   end or a failure follow 16 pieces immediately. It also accepts a 17th
//!   piece. When full, the writer waits for room under its own bound.
//! - at most [`MAX_OPEN`] streams are open at once in a request: one more
//!   is not made ([`BodyStreams::create`] answers none, as when no number
//!   is left), and the caller refuses what needed it;
//! - at most [`MAX_GUEST_MADE`] numbers are noted as streams the code made
//!   ([`BodyStreams::mark_guest`]): one more is not noted, and the stream is
//!   then no stream of the code's.
//!
//! What the table holds at most, then (read from the code, not measured).
//! Bytes are only in queues, 17 messages of at most `wire::MAX_BODY_CHUNK`
//! (64 KiB) each, about 1.1 MiB a stream, and a queue holds bytes only for a
//! body something took: a file's body until it is read to its end or
//! cancelled, and a put's body from its decision on (16 files open at once
//! for a request, "Storage: Bounds"), an outbound call's request body and its
//! answer's body (8 calls under way), the request's own body and the
//! response (one each). About 34 queues, under 40 MiB a request. A body of
//! the code's that a call names is drained only once the call has taken it;
//! a call that is refused, or fails before it takes its body, closes and
//! forgets the stream it named (`runner::host`'s `prepare_call_bodies` and
//! `finish_call_bodies`), so that body leaves nothing here. What else is
//! open holds no bytes: a number, an empty queue and a mark (a stream the
//! code made, noted until it ends or its request does), a few hundred bytes
//! each, at most [`MAX_OPEN`] of them (under 8 MiB). No lower [`MAX_OPEN`]
//! was taken: a request may rightly name a stream of its own in each of its
//! 1,024 calls not yet answered, 16 bodies each.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Weak};

use parking_lot::Mutex;
use tokio::sync::mpsc;

use crate::boundary::{AskedSignal, BodyMessage};
use crate::task::OwnedTask;

/// A stream's number in its request, as the protocol carries it.
pub type StreamId = u64;

/// A queue has this many places plus one for the next message, whether
/// a piece, an end or a failure.
pub const QUEUE: usize = 16;

/// The most streams open at once in one request.
pub const MAX_OPEN: usize = 16_384;

/// What a reader of the request's own body is told when the body failed:
/// it is too large, it stalled, or its client's connection went away (also
/// when the platform closed it under the request). Ingress's words, here so
/// that the table's feeder of that body says them too.
pub const REQUEST_BODY_FAILED: &str =
    "the request's body failed: it is too large, or it stalled, or the client went away";

/// The most numbers noted in one request as streams the code made: the most
/// the engine process lets the code make in one request, open or closed.
pub const MAX_GUEST_MADE: usize = 16_384;

/// The reader of a stream.
pub type Chunks = mpsc::Receiver<BodyMessage>;

/// The writer of a stream.
pub type Feed = mpsc::Sender<BodyMessage>;

/// Why a piece was not written into a stream.
#[derive(Debug, thiserror::Error)]
pub enum WriteError {
    /// There is no stream of that number, or it was closed.
    #[error("there is no stream {0}")]
    Unknown(StreamId),
    /// The stream's reader is gone.
    #[error("the stream's reader is gone")]
    Closed,
}

/// Taking the reader also determines whether a whole-body length applies.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Extent {
    Whole,
    Remainder,
}

enum Reader {
    Available(Chunks, Extent),
    /// The engine may offer the rest to a call. A refusal returns here.
    Engine,
    /// Only a program-fed stream may come back from the engine.
    Gone,
    Taken(Extent),
}

impl Reader {
    fn take(&mut self) -> Option<(Chunks, Extent)> {
        let Self::Available(_, extent) = self else {
            return None;
        };
        let taken = Self::Taken(*extent);
        match std::mem::replace(self, taken) {
            Self::Available(chunks, extent) => Some((chunks, extent)),
            Self::Engine | Self::Gone | Self::Taken(_) => None,
        }
    }
}

/// The call's only reader and the length that applies to its bytes.
pub(crate) struct Taken {
    chunks: Chunks,
    length: Option<u64>,
}

impl Taken {
    pub(crate) fn length(&self) -> Option<u64> {
        self.length
    }

    pub(crate) fn into_chunks(self) -> Chunks {
        self.chunks
    }
}

/// A pump takes the sole sender. Retaining another sender here would
/// hide a pump that exits without a terminal message.
enum Sender {
    Guest(Feed),
    Program,
    Closed,
}

struct Entry {
    feed: Sender,
    reader: Reader,
}

/// A program source owns its sender. It can finish its table entry
/// without keeping the other entries or the request alive.
pub(crate) struct Writer {
    stream: StreamId,
    streams: Weak<BodyStreams>,
    pub(crate) feed: Feed,
}

impl Writer {
    pub(crate) fn id(&self) -> StreamId {
        self.stream
    }

    /// A file or outbound pump calls this after its reader has drained.
    /// The request body stays available until the end of the request.
    pub(crate) fn finished(self) {
        if let Some(streams) = self.streams.upgrade() {
            streams.source_finished(self.stream);
        }
    }
}

/// Only one reader can cross from execution to the client. The writer is
/// no longer available to calls or cancellation through the open table.
enum Handoff {
    Open,
    Sending(StreamId),
    Closed,
}

#[derive(Debug)]
pub(crate) struct ResponseReader {
    streams: Weak<BodyStreams>,
    stream: StreamId,
    chunks: Chunks,
    /// The bridge from Ingress travels only with the request's own reader.
    request: Option<OwnedTask>,
}

impl ResponseReader {
    pub(crate) fn is_request(&self) -> bool {
        self.request.is_some()
    }

    pub(crate) fn poll_recv(
        &mut self,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<BodyMessage>> {
        self.chunks.poll_recv(cx)
    }
}

impl Drop for ResponseReader {
    fn drop(&mut self) {
        if let Some(streams) = self.streams.upgrade() {
            streams.finish_response(self.stream);
        }
    }
}

struct RequestPump {
    stream: StreamId,
    task: OwnedTask,
}

struct State {
    /// The next number; 0 is never one, and the last one is never given.
    next: StreamId,
    open: HashMap<StreamId, Entry>,
    handoff: Handoff,
    /// The numbers of streams the code made, for the request's whole life.
    guest: HashSet<StreamId>,
    /// The request's own body's stream, when it has one: the one stream
    /// whose taking tells Ingress to read the body from the client.
    request: Option<RequestPump>,
    /// The signal that the request's body was asked for.
    asked: Option<AskedSignal>,
}

impl State {
    fn allocate(&mut self) -> Option<StreamId> {
        if !matches!(self.handoff, Handoff::Open) || self.open.len() >= MAX_OPEN {
            return None;
        }
        let id = self.next;
        self.next = id.checked_add(1)?;
        Some(id)
    }

    fn request_body(&self) -> Option<StreamId> {
        self.request.as_ref().map(|pump| pump.stream)
    }

    fn mark_asked_for(&self, stream: StreamId) {
        if self.request_body() == Some(stream)
            && let Some(asked) = &self.asked
        {
            asked.give();
        }
    }
}

/// One request's body streams on the program's side. Shared by the
/// request's Gateway operations, its runner and the pumps of its bodies;
/// one lock, never held across a wait.
pub struct BodyStreams {
    state: Mutex<State>,
}

impl Default for BodyStreams {
    fn default() -> Self {
        Self::new()
    }
}

impl BodyStreams {
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: Mutex::new(State {
                next: 1,
                open: HashMap::new(),
                handoff: Handoff::Open,
                guest: HashSet::new(),
                request: None,
                asked: None,
            }),
        }
    }

    /// Makes a stream and answers its number; none when [`MAX_OPEN`] are
    /// open or no number is left.
    pub fn create(&self) -> Option<StreamId> {
        let mut state = self.state.lock();
        let id = state.allocate()?;
        let (feed, chunks) = mpsc::channel(QUEUE.saturating_add(1));
        state.open.insert(
            id,
            Entry {
                feed: Sender::Guest(feed),
                reader: Reader::Available(chunks, Extent::Whole),
            },
        );
        Some(id)
    }

    /// A writer for a new program-fed stream. Its task sends directly
    /// through the bounded channel even after execution releases the table.
    pub(crate) fn writer(self: &Arc<Self>) -> Option<Writer> {
        let mut state = self.state.lock();
        let stream = state.allocate()?;
        let (feed, chunks) = mpsc::channel(QUEUE.saturating_add(1));
        state.open.insert(
            stream,
            Entry {
                feed: Sender::Program,
                reader: Reader::Available(chunks, Extent::Whole),
            },
        );
        Some(Writer {
            stream,
            streams: Arc::downgrade(self),
            feed,
        })
    }

    /// Writes a piece into a stream, waiting for room. A stream whose reader
    /// is gone loses its writer here.
    pub async fn write(&self, stream: StreamId, message: BodyMessage) -> Result<(), WriteError> {
        let feed = self.feed(stream).ok_or(WriteError::Unknown(stream))?;
        if feed.send(message).await.is_ok() {
            return Ok(());
        }
        if let Some(entry) = self.state.lock().open.get_mut(&stream) {
            entry.feed = Sender::Closed;
        }
        Err(WriteError::Closed)
    }

    /// Only the guest bridge writes through the table.
    pub(crate) fn feed(&self, stream: StreamId) -> Option<Feed> {
        let state = self.state.lock();
        match &state.open.get(&stream)?.feed {
            // A sender's clone is a handle to the same channel.
            Sender::Guest(feed) => Some(feed.clone()),
            Sender::Program | Sender::Closed => None,
        }
    }

    /// Whether this stream still has a registered writer.
    pub(crate) fn has_feed(&self, stream: StreamId) -> bool {
        let state = self.state.lock();
        matches!(state.handoff, Handoff::Sending(id) if id == stream)
            || state
                .open
                .get(&stream)
                .is_some_and(|entry| !matches!(entry.feed, Sender::Closed))
    }

    /// Whether a stream's reader is here, not handed away.
    pub fn has_chunks(&self, stream: StreamId) -> bool {
        self.state
            .lock()
            .open
            .get(&stream)
            .is_some_and(|entry| matches!(entry.reader, Reader::Available(..)))
    }

    /// Takes a reader without a length hint.
    pub fn take(&self, stream: StreamId) -> Option<Chunks> {
        self.take_for_call(stream, None).map(Taken::into_chunks)
    }

    /// Bind the length to the reader under the same lock as the transfer.
    /// After a read the engine can give back only an unknown-length suffix,
    /// even if the program still knows the size of the original source.
    pub(crate) fn take_for_call(
        &self,
        stream: StreamId,
        whole_length: Option<u64>,
    ) -> Option<Taken> {
        let mut state = self.state.lock();
        let (chunks, extent) = state.open.get_mut(&stream)?.reader.take()?;
        state.mark_asked_for(stream);
        let length = match extent {
            Extent::Whole => whole_length,
            Extent::Remainder => None,
        };
        Some(Taken { chunks, length })
    }

    /// Reading by the engine may be followed by a call with the remainder.
    pub fn take_for_engine(&self, stream: StreamId) -> Option<Chunks> {
        let mut state = self.state.lock();
        let entry = state.open.get_mut(&stream)?;
        let (chunks, _) = entry.reader.take()?;
        entry.reader = match entry.feed {
            Sender::Program => Reader::Engine,
            Sender::Guest(_) | Sender::Closed => Reader::Gone,
        };
        state.mark_asked_for(stream);
        Some(chunks)
    }

    /// Offer a temporary reader of the engine's remaining bytes for a call.
    pub fn give_back(&self, stream: StreamId, rest: Chunks) -> bool {
        let mut state = self.state.lock();
        let Some(entry) = state.open.get_mut(&stream) else {
            return false;
        };
        if !matches!(entry.reader, Reader::Engine) {
            return false;
        }
        entry.reader = Reader::Available(rest, Extent::Remainder);
        true
    }

    /// The call did not take the offer. The engine still has the reader.
    pub fn drop_given_back(&self, stream: StreamId) -> bool {
        let mut state = self.state.lock();
        let Some(entry) = state.open.get_mut(&stream) else {
            return false;
        };
        if !matches!(entry.reader, Reader::Available(_, Extent::Remainder)) {
            return false;
        }
        entry.reader = Reader::Engine;
        true
    }

    /// The source of a program-fed stream is finished: the stream is
    /// forgotten, unless the engine process reads it (its rest may still be
    /// given to a call; the request's end closes it).
    fn source_finished(&self, stream: StreamId) {
        let mut state = self.state.lock();
        if state.open.get(&stream).is_some_and(|entry| {
            matches!(
                entry.reader,
                Reader::Engine
                    | Reader::Available(_, Extent::Remainder)
                    | Reader::Taken(Extent::Remainder)
            )
        }) {
            return;
        }
        state.open.remove(&stream);
    }

    /// Whether a stream's reader was handed away.
    pub fn was_taken(&self, stream: StreamId) -> bool {
        self.state
            .lock()
            .open
            .get(&stream)
            .is_some_and(|entry| matches!(entry.reader, Reader::Taken(_)))
    }

    /// Whether the program feeds a stream.
    pub fn is_program_fed(&self, stream: StreamId) -> bool {
        self.state
            .lock()
            .open
            .get(&stream)
            .is_some_and(|entry| matches!(entry.feed, Sender::Program))
    }

    /// Notes that the program feeds a stream it made.
    #[cfg(test)]
    fn mark_program_fed(&self, stream: StreamId) {
        if let Some(entry) = self.state.lock().open.get_mut(&stream) {
            entry.feed = Sender::Program;
        }
    }

    /// Notes a stream as one the code made: the only kind a put or a call
    /// may name as the code's own. False, and nothing noted, past
    /// [`MAX_GUEST_MADE`].
    pub fn mark_guest(&self, stream: StreamId) -> bool {
        let mut state = self.state.lock();
        if state.guest.len() >= MAX_GUEST_MADE && !state.guest.contains(&stream) {
            return false;
        }
        state.guest.insert(stream);
        true
    }

    /// Closes a stream the code's call did not take, and forgets it as one
    /// of the code's: nothing of it stays.
    pub fn forget_guest(&self, stream: StreamId) {
        let removed = {
            let mut state = self.state.lock();
            state.guest.remove(&stream);
            state.open.remove(&stream)
        };
        drop(removed);
    }

    /// Whether the code made a stream of that number in this request.
    pub fn is_guest(&self, stream: StreamId) -> bool {
        self.state.lock().guest.contains(&stream)
    }

    /// The request's own body's stream, when it has one.
    pub fn request_body(&self) -> Option<StreamId> {
        self.state.lock().request_body()
    }

    /// Closes a stream and forgets it.
    pub fn close(&self, stream: StreamId) {
        let removed = self.state.lock().open.remove(&stream);
        // The reader and the writer are dropped outside the lock.
        drop(removed);
    }

    /// Transfer the original channel exactly once. A reader offered back
    /// by the engine represents a remainder and cannot be an unread answer.
    pub(crate) fn take_response(self: &Arc<Self>, stream: StreamId) -> Option<ResponseReader> {
        let mut state = self.state.lock();
        if !matches!(state.handoff, Handoff::Open) || state.guest.contains(&stream) {
            return None;
        }
        let entry = state.open.get(&stream)?;
        if !matches!(entry.feed, Sender::Program)
            || !matches!(entry.reader, Reader::Available(_, Extent::Whole))
        {
            return None;
        }
        let Entry {
            reader: Reader::Available(chunks, _),
            ..
        } = state.open.remove(&stream)?
        else {
            return None;
        };
        state.handoff = Handoff::Sending(stream);
        state.mark_asked_for(stream);
        let request = if state.request_body() == Some(stream) {
            Some(state.request.take()?.task)
        } else {
            None
        };
        Some(ResponseReader {
            streams: Arc::downgrade(self),
            stream,
            chunks,
            request,
        })
    }

    fn finish_response(&self, stream: StreamId) {
        let mut state = self.state.lock();
        if matches!(state.handoff, Handoff::Sending(id) if id == stream) {
            state.handoff = Handoff::Closed;
        }
    }

    /// The response reader and its pumps have already moved out. Nothing
    /// left in this table survives the request.
    pub(crate) fn end(&self) {
        let (ended, pump) = {
            let mut state = self.state.lock();
            if matches!(state.handoff, Handoff::Open) {
                state.handoff = Handoff::Closed;
            }
            state.guest = HashSet::new();
            state.asked = None;
            (std::mem::take(&mut state.open), state.request.take())
        };
        drop(ended);
        drop(pump);
    }

    /// The signal Ingress waits on before it reads the request's body from
    /// the client: given when the body's stream is taken.
    pub fn watch_asked(&self, asked: AskedSignal) {
        self.state.lock().asked = Some(asked);
    }

    /// Makes the request's own body's stream and feeds it from Ingress's
    /// pieces, in a task this table owns; none when no stream can be made.
    /// Ingress says the body's end; a channel that closes with no word (or a
    /// source said gone) is a body that failed, in Ingress's words: the
    /// connection went away under it while the request ran on. One message
    /// ends the body, its end or its failure, and nothing follows it.
    pub fn pump_request_body(
        self: &Arc<Self>,
        mut chunks: mpsc::Receiver<BodyMessage>,
    ) -> Option<StreamId> {
        let writer = self.writer()?;
        let stream = writer.id();
        let pump = OwnedTask::spawn(async move {
            loop {
                let ending = match chunks.recv().await {
                    Some(BodyMessage::Chunk(bytes)) => {
                        if writer.feed.send(BodyMessage::Chunk(bytes)).await.is_err() {
                            // The stream's reader is gone.
                            return;
                        }
                        continue;
                    }
                    Some(BodyMessage::End) => BodyMessage::End,
                    Some(BodyMessage::Failure(words)) => BodyMessage::Failure(words),
                    Some(BodyMessage::Gone) | None => {
                        BodyMessage::Failure(REQUEST_BODY_FAILED.to_owned())
                    }
                };
                drop(writer.feed.send(ending).await);
                return;
            }
        });
        let mut state = self.state.lock();
        if state.request.is_some() || !matches!(state.handoff, Handoff::Open) {
            state.open.remove(&stream);
            return None;
        }
        state.request = Some(RequestPump { stream, task: pump });
        Some(stream)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;

    fn piece(text: &'static str) -> BodyMessage {
        BodyMessage::Chunk(Bytes::from_static(text.as_bytes()))
    }

    #[tokio::test]
    async fn a_stream_is_made_written_and_read() {
        let streams = BodyStreams::new();
        let id = streams.create().expect("a stream");
        assert_eq!(id, 1);
        streams.write(id, piece("test")).await.expect("written");
        let mut chunks = streams.take(id).expect("its reader");
        match chunks.recv().await {
            Some(BodyMessage::Chunk(bytes)) => assert_eq!(bytes, Bytes::from_static(b"test")),
            other => panic!("expected a piece, got {other:?}"),
        }
        assert!(streams.was_taken(id));
        assert!(streams.take(id).is_none());
    }

    #[tokio::test]
    async fn a_closed_stream_is_forgotten() {
        let streams = BodyStreams::new();
        let id = streams.create().expect("a stream");
        streams.close(id);
        assert!(!streams.has_feed(id));
        assert!(!streams.has_chunks(id));
        assert!(matches!(
            streams.write(id, piece("late")).await,
            Err(WriteError::Unknown(_))
        ));
    }

    #[tokio::test]
    async fn a_full_stream_still_takes_its_end() {
        let streams = BodyStreams::new();
        let id = streams.create().expect("a stream");
        let feed = streams.feed(id).expect("its writer");
        for _ in 0..QUEUE {
            feed.try_send(piece("x")).expect("room below the mark");
        }
        // The place past the mark is the end's.
        feed.try_send(BodyMessage::End).expect("room for the end");
        assert!(feed.try_send(piece("more")).is_err());
        let mut chunks = streams.take(id).expect("its reader");
        let mut pieces = 0;
        while let Some(message) = chunks.recv().await {
            match message {
                BodyMessage::Chunk(_) => pieces += 1,
                BodyMessage::End => break,
                BodyMessage::Failure(error) => panic!("failed: {error}"),
                BodyMessage::Gone => panic!("gone"),
            }
        }
        assert_eq!(pieces, QUEUE);
    }

    #[tokio::test]
    async fn a_writer_waits_for_room() {
        let streams = Arc::new(BodyStreams::new());
        let id = streams.create().expect("a stream");
        for _ in 0..=QUEUE {
            streams.write(id, piece("x")).await.expect("room");
        }
        let waiting = streams.write(id, piece("one more"));
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(50), waiting)
                .await
                .is_err(),
            "a full stream's writer waits"
        );
        let mut chunks = streams.take(id).expect("its reader");
        drop(chunks.recv().await);
        streams
            .write(id, piece("one more"))
            .await
            .expect("room again");
    }

    #[tokio::test]
    async fn a_writer_whose_reader_left_loses_its_writer() {
        let streams = BodyStreams::new();
        let id = streams.create().expect("a stream");
        drop(streams.take(id));
        assert!(matches!(
            streams.write(id, piece("x")).await,
            Err(WriteError::Closed)
        ));
        assert!(!streams.has_feed(id));
    }

    #[test]
    fn no_more_than_the_bound_are_open() {
        let streams = BodyStreams::new();
        for _ in 0..MAX_OPEN {
            assert!(streams.create().is_some());
        }
        assert!(streams.create().is_none());
        streams.close(1);
        assert!(streams.create().is_some());
    }

    #[test]
    fn no_more_than_the_bound_are_noted_as_the_code_s() {
        let streams = BodyStreams::new();
        let made = u64::try_from(MAX_GUEST_MADE).expect("a number");
        for id in 1..=made {
            assert!(streams.mark_guest(id));
        }
        assert!(!streams.mark_guest(made + 1));
        assert!(streams.mark_guest(1));
        assert!(!streams.is_guest(made + 1));
    }

    #[test]
    fn a_rest_comes_back_only_to_a_program_fed_stream_the_engine_reads() {
        let streams = BodyStreams::new();
        let id = streams.create().expect("a stream");
        // The code's own stream: the engine's taking is no handoff.
        let rest = streams.take_for_engine(id).expect("its reader");
        assert!(!streams.give_back(id, rest));

        let fed = streams.create().expect("a stream");
        streams.mark_program_fed(fed);
        let rest = streams.take_for_engine(fed).expect("its reader");
        assert!(!streams.was_taken(fed));
        assert!(streams.give_back(fed, rest));
        // The source's end does not forget a stream the engine reads.
        streams.source_finished(fed);
        assert!(streams.has_chunks(fed));
        assert!(streams.drop_given_back(fed));
        assert!(!streams.drop_given_back(fed));
    }

    #[test]
    fn a_finished_source_is_forgotten_when_the_engine_does_not_read_it() {
        let streams = BodyStreams::new();
        let id = streams.create().expect("a stream");
        streams.mark_program_fed(id);
        streams.source_finished(id);
        assert!(!streams.has_feed(id));
        assert!(!streams.is_program_fed(id));
    }

    #[test]
    fn the_end_keeps_only_the_response_s_stream() {
        let streams = Arc::new(BodyStreams::new());
        let stale = streams.create().expect("a stream");
        streams.mark_program_fed(stale);
        assert!(streams.take(stale).is_some());
        assert!(streams.take_response(stale).is_none());
        let kept = streams.create().expect("a stream");
        let gone = streams.create().expect("a stream");
        let other = streams.create().expect("a stream");
        assert!(streams.mark_guest(gone));
        assert!(streams.take_response(gone).is_none());
        streams.mark_program_fed(kept);
        streams.mark_program_fed(other);
        let response = streams.take_response(kept).expect("unread response");
        assert!(streams.take_response(kept).is_none());
        assert!(streams.take_response(other).is_none());
        assert!(streams.take(kept).is_none());
        streams.end();
        assert!(streams.has_feed(kept));
        assert!(!streams.has_feed(other));
        assert!(!streams.has_feed(gone));
        assert!(!streams.is_guest(gone));
        drop(response);
        assert!(!streams.has_feed(kept));
    }

    #[tokio::test]
    async fn taking_the_request_s_body_asks_for_it() {
        let streams = Arc::new(BodyStreams::new());
        let crate::boundary::AskedChannel { signal, mut asked } =
            crate::boundary::BodyAsked::channel();
        streams.watch_asked(signal);
        let (sender, receiver) = mpsc::channel(4);
        let id = streams.pump_request_body(receiver).expect("a stream");
        assert_eq!(streams.request_body(), Some(id));
        assert!(streams.is_program_fed(id));
        sender
            .send(BodyMessage::Chunk(Bytes::from_static(b"body")))
            .await
            .expect("sent");
        sender.send(BodyMessage::End).await.expect("sent");
        drop(sender);
        let mut chunks = streams.take(id).expect("its reader");
        assert_eq!(asked.wait().await, crate::boundary::Asked::Asked);
        assert!(matches!(chunks.recv().await, Some(BodyMessage::Chunk(_))));
        assert!(matches!(chunks.recv().await, Some(BodyMessage::End)));
    }

    /// What the reader of the request's body reads after `said`, the body's
    /// one piece and then what Ingress said or did not say.
    async fn read_after(said: Option<BodyMessage>) -> Vec<BodyMessage> {
        let streams = Arc::new(BodyStreams::new());
        let (sender, receiver) = mpsc::channel(4);
        let id = streams.pump_request_body(receiver).expect("a stream");
        sender
            .send(BodyMessage::Chunk(Bytes::from_static(b"piece")))
            .await
            .expect("sent");
        if let Some(said) = said {
            sender.send(said).await.expect("sent");
        }
        drop(sender);
        let mut chunks = streams.take(id).expect("its reader");
        let mut read = Vec::new();
        // To the first message that ends the body; then nothing is queued
        // behind it.
        while let Some(message) = chunks.recv().await {
            let terminal = !matches!(message, BodyMessage::Chunk(_));
            read.push(message);
            if terminal {
                break;
            }
        }
        tokio::task::yield_now().await;
        assert!(
            chunks.try_recv().is_err(),
            "nothing after the end: {read:?}"
        );
        read
    }

    #[tokio::test]
    async fn a_request_body_whose_end_is_said_ends() {
        let read = read_after(Some(BodyMessage::End)).await;
        assert!(
            matches!(read.as_slice(), [BodyMessage::Chunk(_), BodyMessage::End]),
            "{read:?}"
        );
    }

    #[tokio::test]
    async fn a_request_body_whose_channel_closes_with_no_word_failed_and_nothing_follows() {
        let read = read_after(None).await;
        assert!(
            matches!(read.as_slice(), [BodyMessage::Chunk(_), BodyMessage::Failure(words)] if words == REQUEST_BODY_FAILED),
            "{read:?}"
        );
    }

    #[tokio::test]
    async fn a_request_body_that_failed_is_failed_once_and_never_ended() {
        let read = read_after(Some(BodyMessage::Failure("stalled".to_owned()))).await;
        assert!(
            matches!(read.as_slice(), [BodyMessage::Chunk(_), BodyMessage::Failure(words)] if words == "stalled"),
            "{read:?}"
        );
    }
}
