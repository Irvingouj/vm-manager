use bytes::Bytes;
use futures::task::AtomicWaker;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::task::Waker;
use tokio::sync::{mpsc, watch};

use super::call_args;

pub type StreamId = u64;

/// Default high water mark for stream buffers (number of chunks)
/// This provides backpressure when the consumer is slow
pub const DEFAULT_HIGH_WATER_MARK: usize = 16;

/// The largest chunk a guest may write to the host (blackbox/CONTRACT.md,
/// "Storage: Bounds"): 64 KiB. The platform's own response pump cuts larger
/// chunks into pieces (`js/stream_body.js`); a guest reaching past it for a
/// larger one is refused (vendor/VENDORED.md, patch 7).
pub const MAX_CHUNK_BYTES: usize = 64 * 1024;

/// Streams of a guest's own towards the host, for one request: 16
/// (blackbox/CONTRACT.md, "Storage: Bounds"); one more is an error thrown to
/// the guest (vendor/VENDORED.md, patch 8).
pub const MAX_GUEST_STREAMS: usize = 16;

/// The most streams of its own a guest may make in one request in all, open
/// or closed (patch 17): what bounds the set of their ids, which is kept for
/// the whole request (patch 12).
pub const MAX_GUEST_STREAMS_MADE: usize = 16_384;

/// A chunk of data from a stream
#[derive(Debug, Clone)]
pub enum StreamChunk {
    /// Data chunk (bytes)
    Data(Bytes),
    /// Stream finished successfully
    Done,
    /// Stream errored
    Error(String),
}

/// A response body that was a stream the host itself feeds: whether the
/// guest had read from it before the response was read (vendor/VENDORED.md,
/// patch 6), and which stream it is, so the host can take over what feeds
/// it for a body it sends itself (patch 14). A body the guest did not read
/// is the host's to send itself; one it began to read is not.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HostResponse {
    pub read: bool,
    /// The host-fed stream the response's body is.
    pub id: StreamId,
}

/// Manages all active streams and their communication channels
/// Stores both senders (for writing) and receivers (for reading) internally
/// Uses bounded channels for backpressure support
#[derive(Clone)]
pub struct StreamManager {
    /// Senders for writing chunks to streams (bounded for backpressure)
    senders: Arc<Mutex<HashMap<StreamId, mpsc::Sender<StreamChunk>>>>,
    /// Receivers for reading chunks from streams (taken temporarily during reads)
    receivers: Arc<Mutex<HashMap<StreamId, mpsc::Receiver<StreamChunk>>>>,
    /// Stream metadata (URL for debugging)
    metadata: Arc<Mutex<HashMap<StreamId, String>>>,
    /// Streams the host feeds (a request's body; later a file's): their ids
    /// and whether the guest has read from them.
    host_fed: Arc<Mutex<HashMap<StreamId, bool>>>,
    /// One-shot notifications installed by the engine for streams it feeds
    /// across the program boundary. A watcher cannot miss a read that began
    /// before it was installed: `watch_host_fed_read` returns an already-set
    /// watch in that case.
    first_reads: Arc<Mutex<HashMap<StreamId, watch::Sender<bool>>>>,
    /// The response's body, when it was a host-fed stream: see [`HostResponse`].
    host_response: Arc<Mutex<Option<HostResponse>>>,
    /// The answer's headers passed their bound (patch 56): the host answers
    /// the request as ended at that limit.
    answer_headers_past: Arc<std::sync::atomic::AtomicBool>,
    /// The most bytes a body the code made whole may have (patch 59): the
    /// request's `response-size`, set by the host; none until then.
    answer_body_bound: Arc<std::sync::atomic::AtomicUsize>,
    /// A body the code made whole passed `answer_body_bound` and was
    /// refused before it was copied (patch 59).
    answer_body_past: Arc<std::sync::atomic::AtomicBool>,
    /// Streams of the guest's own made towards the host in this context
    /// (patch 8): at most [`MAX_GUEST_STREAMS`], and the only ids the
    /// guest's own response natives may write to (patch 12).
    guest_streams: Arc<Mutex<HashSet<StreamId>>>,
    /// Those of `guest_streams` that were open when last looked at (patch
    /// 17): never more than [`MAX_GUEST_STREAMS`], so counting the open ones
    /// does not walk every stream the request ever made.
    guest_open: Arc<Mutex<Vec<StreamId>>>,
    /// Host-fed streams claimed by a binding call until the program says
    /// whether the Gateway took the body. Reads wait on the bounded set of
    /// in-flight calls rather than racing a deferred handoff.
    call_claims: Arc<Mutex<HashMap<StreamId, Arc<Mutex<StreamClaimState>>>>>,
    /// Host-fed streams the response took to send (patch 11): their sending
    /// goes on after the event, so they are not closed with the request.
    taken: Arc<Mutex<HashSet<StreamId>>>,
    /// Host-fed streams whose terminal chunk the guest has read.
    host_fed_ended: Arc<Mutex<HashSet<StreamId>>>,
    /// Host-fed streams with a read temporarily holding the receiver outside
    /// the table. Protected with `engine_handoffs` for source-end cleanup.
    reads_in_flight: Arc<Mutex<HashSet<StreamId>>>,
    /// Host-fed streams whose receiver is being read through the engine
    /// boundary and may later be handed to a Gateway call. Bounded by the
    /// request's 1,024-call limit plus its one request-body stream.
    engine_handoffs: Arc<Mutex<HashSet<StreamId>>>,
    /// Streams of the guest's own named as a call's body while the host
    /// decides whether the call takes it (patch 54), with how many calls
    /// name each: a cancel of one does nothing, as of one taken.
    call_held: Arc<Mutex<HashMap<StreamId, usize>>>,
    /// The request's own body's stream, when it has one: the only stream
    /// whose reads (or the response taking it, or a put) tell the host to
    /// read the body from the client (patch 15). A file's body the host
    /// feeds is not it — reading one asks for nothing.
    request_body: Arc<Mutex<Option<StreamId>>>,
    /// Wakes the engine when the request's stream is made by the runtime.
    request_body_changed: watch::Sender<Option<StreamId>>,
    /// Whether the guest (or the response) has asked for the host-fed body:
    /// the host reads it only then (patch 9). The channel says once, and
    /// stays said.
    asked: Arc<Mutex<Option<watch::Sender<bool>>>>,
    /// The host's precheck of a call's arguments (patch 17): asked by
    /// `__nativeBindingInvoke` before a call's text within its own bound
    /// is copied or parsed, so that a call the host would refuse for
    /// what its request or the program holds is refused without that
    /// work. The host attaches one per request, like `asked`; `clear()`
    /// leaves it, for the same reason.
    call_precheck: Arc<Mutex<Option<call_args::Precheck>>>,
    /// Reserves the exact call size after the pre-copy bound check.
    call_reservation: Arc<Mutex<Option<call_args::Reservation>>>,
    /// Releases a reservation when a native call fails before the inline
    /// host handler can take it.
    call_reservation_cancel: Arc<Mutex<Option<call_args::CancelReservation>>>,
    /// Next stream ID to allocate
    next_id: Arc<Mutex<StreamId>>,
    /// High water mark for new streams
    high_water_mark: usize,
    /// Waker of the event loop that owns these streams. A consumer leaving is
    /// seen here and nowhere else, and the loop it has to reach is otherwise
    /// waiting on a channel that no one will write to again.
    waker: Arc<AtomicWaker>,
    /// Streams with a read the code asked (`__nativeStreamRead`) and that
    /// has not been answered (vendor/VENDORED.md, patch 61): at most one for
    /// each stream, so at most one for each stream the request has open.
    guest_reads: Arc<Mutex<HashSet<StreamId>>>,
    /// Streams written through `try_write_chunk` that were given their
    /// terminal chunk, an end or an error (patch 62): a stream ends once, and
    /// nothing more is queued for it. Bounded by the streams that exist: an
    /// id leaves with its stream.
    ended: Arc<Mutex<HashSet<StreamId>>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StreamClaimOutcome {
    Taken,
    Released,
    Closed,
}

struct StreamClaimState {
    owners: usize,
    outcome: Option<StreamClaimOutcome>,
    changed: watch::Sender<Option<StreamClaimOutcome>>,
}

enum ReadStart {
    Claimed(watch::Receiver<Option<StreamClaimOutcome>>),
    Reading(mpsc::Receiver<StreamChunk>, bool),
    Missing,
}

/// An engine-side claim on a host-fed stream. Dropping an unsettled claim
/// releases it so an aborted call cannot leave guest reads waiting.
pub struct StreamClaim {
    manager: StreamManager,
    stream_id: StreamId,
    state: Arc<Mutex<StreamClaimState>>,
    settled: bool,
}

impl StreamClaim {
    /// The Gateway took the program-side stream; reads now fail as they do
    /// after the stream has been handed away.
    pub fn taken(mut self) {
        self.settle(StreamClaimOutcome::Taken);
    }

    /// The Gateway did not take the stream; reads may continue from it.
    pub fn release(mut self) {
        self.settle(StreamClaimOutcome::Released);
    }

    fn settle(&mut self, outcome: StreamClaimOutcome) {
        if !self.settled {
            self.manager
                .settle_call_claim(self.stream_id, &self.state, outcome);
            self.settled = true;
        }
    }
}

impl Drop for StreamClaim {
    fn drop(&mut self) {
        self.settle(StreamClaimOutcome::Released);
    }
}

impl StreamManager {
    fn start_read(&self, stream_id: StreamId) -> ReadStart {
        // Claims, receiver removal and source completion share this lock:
        // a call claim prevents a later read from taking its stand-in.
        let _state = self
            .engine_handoffs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let claim = self
            .call_claims
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&stream_id)
            .map(Arc::clone);
        if let Some(claim) = claim {
            let claim = claim
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            return ReadStart::Claimed(claim.changed.subscribe());
        }
        if self
            .taken
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(&stream_id)
        {
            return ReadStart::Missing;
        }
        let Some(rx) = self
            .receivers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&stream_id)
        else {
            return ReadStart::Missing;
        };

        // A read of the request's own body is the guest asking for it,
        // which the host reads only then (patch 9). Only that one marks it
        // (patch 15); reading a file asks for nothing.
        let is_host_fed = {
            let mut host_fed = self
                .host_fed
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match host_fed.get_mut(&stream_id) {
                Some(read) => {
                    if !*read {
                        *read = true;
                        if let Some(first_read) = self
                            .first_reads
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .remove(&stream_id)
                        {
                            first_read.send_replace(true);
                        }
                    }
                    true
                }
                None => false,
            }
        };
        if is_host_fed {
            self.reads_in_flight
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(stream_id);
        }
        ReadStart::Reading(rx, is_host_fed)
    }

    pub fn new() -> Self {
        Self::with_high_water_mark(DEFAULT_HIGH_WATER_MARK)
    }

    /// Create a StreamManager with a custom high water mark
    pub fn with_high_water_mark(high_water_mark: usize) -> Self {
        let (request_body_changed, _) = watch::channel(None);
        Self {
            senders: Arc::new(Mutex::new(HashMap::new())),
            receivers: Arc::new(Mutex::new(HashMap::new())),
            metadata: Arc::new(Mutex::new(HashMap::new())),
            host_fed: Arc::new(Mutex::new(HashMap::new())),
            first_reads: Arc::new(Mutex::new(HashMap::new())),
            host_response: Arc::new(Mutex::new(None)),
            answer_headers_past: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            answer_body_bound: Arc::new(std::sync::atomic::AtomicUsize::new(usize::MAX)),
            answer_body_past: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            guest_streams: Arc::new(Mutex::new(HashSet::new())),
            guest_open: Arc::new(Mutex::new(Vec::new())),
            call_claims: Arc::new(Mutex::new(HashMap::new())),
            taken: Arc::new(Mutex::new(HashSet::new())),
            host_fed_ended: Arc::new(Mutex::new(HashSet::new())),
            reads_in_flight: Arc::new(Mutex::new(HashSet::new())),
            engine_handoffs: Arc::new(Mutex::new(HashSet::new())),
            call_held: Arc::new(Mutex::new(HashMap::new())),
            request_body: Arc::new(Mutex::new(None)),
            request_body_changed,
            asked: Arc::new(Mutex::new(None)),
            call_precheck: Arc::new(Mutex::new(None)),
            call_reservation: Arc::new(Mutex::new(None)),
            call_reservation_cancel: Arc::new(Mutex::new(None)),
            next_id: Arc::new(Mutex::new(1)),
            high_water_mark,
            waker: Arc::new(AtomicWaker::new()),
            guest_reads: Arc::new(Mutex::new(HashSet::new())),
            ended: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    /// Register the event loop that runs the guests writing these streams.
    /// Must happen on every poll: a waker only belongs to the poll it came from.
    pub fn register_waker(&self, waker: &Waker) {
        self.waker.register(waker);
    }

    /// Create a new stream and return its ID, or refuse when no ID remains.
    /// Advancing first means the final integer is never issued as a stream
    /// number and can name no stream at the program boundary.
    /// The receiver is stored internally and can be read via `read_chunk`
    /// Uses bounded channel with high_water_mark capacity for backpressure
    ///
    /// The channel holds one slot more than the high water mark, reserved for
    /// the terminal marker: a stream has a single producer, and a `Done` that
    /// does not fit is a consumer waiting forever for a body that ended.
    pub fn create_stream(&self, url: String) -> Option<StreamId> {
        let id = {
            let mut next_id = self.next_id.lock().unwrap();
            let id = *next_id;
            *next_id = id.checked_add(1)?;
            id
        };
        let (tx, rx) = mpsc::channel(self.high_water_mark + 1);

        self.senders.lock().unwrap().insert(id, tx);
        self.receivers.lock().unwrap().insert(id, rx);
        self.metadata.lock().unwrap().insert(id, url);

        Some(id)
    }

    /// Write a chunk to a stream (async - waits if buffer is full for backpressure)
    /// Called by Rust when data arrives from upstream
    /// When the channel is closed (receiver dropped), removes the sender from the map
    pub async fn write_chunk(&self, stream_id: StreamId, chunk: StreamChunk) -> Result<(), String> {
        // Get a clone of the sender (so we don't hold the lock during await)
        let tx = {
            let senders = self.senders.lock().unwrap();
            senders.get(&stream_id).cloned()
        };

        if let Some(tx) = tx {
            match tx.send(chunk).await {
                Ok(()) => Ok(()),
                Err(_) => {
                    // Receiver was dropped (client disconnected) - remove sender from map
                    self.senders.lock().unwrap().remove(&stream_id);
                    Err("Stream channel closed".to_string())
                }
            }
        } else {
            Err(format!("Stream {} not found", stream_id))
        }
    }

    /// Try to write a chunk without waiting (returns error if buffer is full)
    /// Useful for non-async contexts
    /// When the channel is closed (receiver dropped), removes the sender from the map
    ///
    /// Data stops at the high water mark, so the slot beyond it stays free for
    /// `Done` and `Error`. A caller that cannot wait for the consumer, like the
    /// JavaScript side of a response body, can always end the stream it wrote.
    ///
    /// Patched (vendor/VENDORED.md, patch 62): a stream ends once. After its
    /// end or its error has been taken, every further chunk, end or error is
    /// refused here and queued nowhere, so the one slot the terminal chunk
    /// has is used once and the channel holds at most its high water mark of
    /// data and one terminal chunk.
    pub fn try_write_chunk(&self, stream_id: StreamId, chunk: StreamChunk) -> Result<(), String> {
        let mut senders = self.senders.lock().unwrap();

        if let Some(tx) = senders.get(&stream_id) {
            let terminal = matches!(chunk, StreamChunk::Done | StreamChunk::Error(_));

            if self.has_ended(stream_id) {
                return Err(format!("Stream {stream_id} has ended"));
            }

            if !terminal && tx.capacity() <= 1 {
                return Err("Stream buffer full (backpressure)".to_string());
            }

            match tx.try_send(chunk) {
                Ok(()) => {
                    if terminal {
                        self.ended
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .insert(stream_id);
                    }
                    Ok(())
                }
                Err(mpsc::error::TrySendError::Full(_)) => {
                    Err("Stream buffer full (backpressure)".to_string())
                }
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    // Receiver was dropped (client disconnected) - remove sender from map
                    // This makes has_sender() return false, which __responseStreamIsClosed uses
                    senders.remove(&stream_id);
                    Err("Stream channel closed".to_string())
                }
            }
        } else {
            Err(format!("Stream {} not found", stream_id))
        }
    }

    /// Whether `stream_id` was given its end or its error through
    /// [`StreamManager::try_write_chunk`] (patch 62).
    pub fn has_ended(&self, stream_id: StreamId) -> bool {
        self.ended
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(&stream_id)
    }

    /// Begins a read the code asked of `stream_id` (patch 61), deciding
    /// where it is asked whether it may be: not while a read of the stream
    /// is under way, and only of a stream the request has open (its
    /// receiver here to be read, or a call's claim on it that the read
    /// waits for, as [`StreamManager::read_chunk`] reads it). A stream that
    /// its producer ended still has its receiver here, with the end in it,
    /// so a read of it gets that end; one the code cancelled, or the
    /// response took, is not open.
    pub fn begin_guest_read(&self, stream_id: StreamId) -> Result<(), &'static str> {
        // The stream's state is read first, then the reads under way, so that
        // no lock is held over `engine_handoffs` (which `clear` takes first).
        let open = {
            let _state = self
                .engine_handoffs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let claimed = self
                .call_claims
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .contains_key(&stream_id);
            claimed
                || (!self
                    .taken
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .contains(&stream_id)
                    && self
                        .receivers
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .contains_key(&stream_id))
        };
        if !open {
            return Err("it is not a stream this request has open");
        }
        if !self
            .guest_reads
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(stream_id)
        {
            return Err("a read of this stream is under way");
        }
        Ok(())
    }

    /// The read of `stream_id` the code asked was answered (patch 61).
    pub fn end_guest_read(&self, stream_id: StreamId) {
        self.guest_reads
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&stream_id);
    }

    /// Read the next chunk from a stream (async, called from scheduler)
    /// This temporarily takes ownership of the receiver to await on it
    pub async fn read_chunk(&self, stream_id: StreamId) -> Result<StreamChunk, String> {
        // Take the receiver temporarily (only one reader at a time - matches
        // ReadableStream semantics). Nothing to take means there is nothing
        // to read: the guest closed the stream, or another read holds it. A
        // read that can read nothing neither marks the body read nor asks
        // for it (patch 12: a read after a cancel does not ask the client
        // for the body).
        // Source completion uses the same lock: it cannot erase a stream
        // between removing its receiver and recording this read in flight.
        let (mut rx, is_host_fed) = loop {
            match self.start_read(stream_id) {
                ReadStart::Reading(rx, is_host_fed) => break (rx, is_host_fed),
                ReadStart::Missing => {
                    return Err(format!(
                        "Stream {} not found or already being read",
                        stream_id
                    ));
                }
                ReadStart::Claimed(mut changed) => loop {
                    let outcome = *changed.borrow_and_update();
                    match outcome {
                        Some(StreamClaimOutcome::Taken) => {
                            return Err(format!(
                                "Stream {} not found or already being read",
                                stream_id
                            ));
                        }
                        Some(StreamClaimOutcome::Released) => break,
                        Some(StreamClaimOutcome::Closed) => {
                            return Err("Stream closed unexpectedly".to_string());
                        }
                        None => {
                            // Waits for the program's word on the call that
                            // claimed this stream. It has no timer of its
                            // own: the claim is settled with the call's
                            // decision, released when the call's task is
                            // dropped, and closed with the stream at the
                            // request's end, which the request's own time
                            // bounds (vendor/VENDORED.md, patch 48).
                            if changed.changed().await.is_err() {
                                return Err("Stream closed unexpectedly".to_string());
                            }
                        }
                    }
                },
            }
        };
        if is_host_fed && self.request_body() == Some(stream_id) {
            self.mark_asked();
        }

        {
            let result = rx.recv().await;

            // Put it back for next read (unless stream is done/errored)
            if let Some(ref chunk) = result {
                match chunk {
                    StreamChunk::Done | StreamChunk::Error(_) => {
                        // Don't put back - stream is finished
                    }
                    StreamChunk::Data(_) => {
                        // A stream closed while this read was in flight (the
                        // request ended, or the guest cancelled it) stays
                        // closed. The sender is checked and the receiver put
                        // back under the one `senders` lock that
                        // `close_stream` removes it under, so no interleaving
                        // can leave a receiver in the map for a stream with
                        // no sender (patch 11).
                        let senders = self
                            .senders
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        if senders.contains_key(&stream_id) {
                            self.receivers
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .insert(stream_id, rx);
                        }
                    }
                }
            }
            if is_host_fed {
                let _state = self
                    .engine_handoffs
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                self.reads_in_flight
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(&stream_id);
                let ended = result.as_ref().is_some_and(|chunk| {
                    matches!(chunk, StreamChunk::Done | StreamChunk::Error(_))
                });
                if ended {
                    let was_taken = self
                        .taken
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .contains(&stream_id);
                    self.forget_engine_host_fed_payload(stream_id, true, was_taken);
                }
            }

            result.ok_or_else(|| "Stream closed unexpectedly".to_string())
        }
    }

    /// Take the receiver from a stream (for passing to HttpBody::Stream)
    /// The sender remains active for writing chunks
    pub fn take_receiver(&self, stream_id: StreamId) -> Option<mpsc::Receiver<StreamChunk>> {
        let _state = self
            .engine_handoffs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let receiver = self
            .receivers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&stream_id);
        // Nothing was there to take (the guest closed it, or a read holds it
        // right now): nothing is asked for and nothing is the host's.
        let receiver = receiver?;
        // The request's own body taken for the response (or a put) is one
        // the host is about to send or write: it asked for it, and the
        // host reads it from then on (patch 9). Only that one marks it
        // (patch 15): a file's body taken is not the request's, and taking
        // it asks for nothing. A stream the guest cancelled was closed, so
        // nothing is taken here and the cancel's "do not ask" stands
        // (patch 12).
        if self.request_body() == Some(stream_id) {
            self.mark_asked();
        }
        self.taken
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(stream_id);
        Some(receiver)
    }

    /// Whether a stream's receiver is in the manager, not held by a read or
    /// another owner.
    pub fn has_receiver(&self, stream_id: StreamId) -> bool {
        self.receivers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(&stream_id)
    }

    /// Claims a host-fed stand-in synchronously with a call. A read that
    /// arrives while the Gateway decides whether it takes the program stream
    /// waits until the claim is taken, released, or the request ends.
    pub fn claim_host_fed_for_call(&self, stream_id: StreamId) -> Option<StreamClaim> {
        let _state = self
            .engine_handoffs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !self
            .host_fed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(&stream_id)
            || self
                .taken
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .contains(&stream_id)
        {
            return None;
        }
        let state = {
            let mut claims = self
                .call_claims
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            Arc::clone(claims.entry(stream_id).or_insert_with(|| {
                let (changed, _receiver) = watch::channel(None);
                Arc::new(Mutex::new(StreamClaimState {
                    owners: 0,
                    outcome: None,
                    changed,
                }))
            }))
        };
        let mut claim = state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let owners = claim.owners.checked_add(1)?;
        if claim.outcome.is_some() {
            return None;
        }
        claim.owners = owners;
        drop(claim);
        Some(StreamClaim {
            manager: self.clone(),
            stream_id,
            state,
            settled: false,
        })
    }

    fn settle_call_claim(
        &self,
        stream_id: StreamId,
        state: &Arc<Mutex<StreamClaimState>>,
        outcome: StreamClaimOutcome,
    ) {
        let _handoffs = self
            .engine_handoffs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut claims = self
            .call_claims
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(current) = claims.get(&stream_id).map(Arc::clone) else {
            return;
        };
        if !Arc::ptr_eq(&current, state) {
            return;
        }
        let mut claim = state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if claim.outcome.is_some() {
            return;
        }
        if outcome == StreamClaimOutcome::Taken {
            self.taken
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(stream_id);
            claim.outcome = Some(outcome);
            claim.changed.send_replace(Some(outcome));
            claims.remove(&stream_id);
        } else {
            claim.owners = claim.owners.saturating_sub(1);
            if claim.owners == 0 {
                claim.outcome = Some(outcome);
                claim.changed.send_replace(Some(outcome));
                claims.remove(&stream_id);
            }
        }
    }

    fn close_call_claim(&self, stream_id: StreamId) {
        let state = self
            .call_claims
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&stream_id);
        if let Some(state) = state {
            let mut claim = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            claim.outcome = Some(StreamClaimOutcome::Closed);
            claim.changed.send_replace(Some(StreamClaimOutcome::Closed));
        }
    }

    fn close_call_claims(&self, keep: impl Fn(&StreamId) -> bool) {
        let claims = {
            let mut claims = self
                .call_claims
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let ids = claims.keys().filter(|id| !keep(id)).copied().collect::<Vec<_>>();
            ids.into_iter()
                .filter_map(|id| claims.remove(&id))
                .collect::<Vec<_>>()
        };
        for state in claims {
            let mut claim = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            claim.outcome = Some(StreamClaimOutcome::Closed);
            claim.changed.send_replace(Some(StreamClaimOutcome::Closed));
        }
    }

    /// Takes a host-fed receiver for the engine's bridge, without marking the
    /// body as handed to a Gateway operation. A request body still tells the
    /// host to read from the client when its receiver is taken.
    pub fn take_receiver_for_engine(
        &self,
        stream_id: StreamId,
    ) -> Option<mpsc::Receiver<StreamChunk>> {
        let mut engine_handoffs = self
            .engine_handoffs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let receiver = self
            .receivers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&stream_id)?;
        if self
            .host_fed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(&stream_id)
        {
            engine_handoffs.insert(stream_id);
        }
        if self.request_body() == Some(stream_id) {
            self.mark_asked();
        }
        Some(receiver)
    }

    /// Installs the unread remainder of a host-fed stream after its engine
    /// stand-in has been read. Its marker stays `$native`, so a Gateway takes
    /// this receiver under the original program-side stream id.
    pub fn replace_host_fed_receiver(
        &self,
        stream_id: StreamId,
        receiver: mpsc::Receiver<StreamChunk>,
    ) -> bool {
        let engine_handoffs = self
            .engine_handoffs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !engine_handoffs.contains(&stream_id) {
            return false;
        }
        let has_sender = self
            .senders
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(&stream_id);
        let is_host_fed = self
            .host_fed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(&stream_id);
        let was_taken = self
            .taken
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(&stream_id);
        if !has_sender || !is_host_fed || was_taken {
            return false;
        }
        let mut receivers = self
            .receivers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if receivers.contains_key(&stream_id) {
            return false;
        }
        receivers.insert(stream_id, receiver);
        true
    }

    /// Drops a temporary engine-handoff receiver after a Gateway refusal.
    /// The original host-fed stream and its engine-owned remainder stay
    /// available to the guest.
    pub fn remove_deferred_host_fed_receiver(&self, stream_id: StreamId) -> bool {
        let _state = self
            .engine_handoffs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self
            .taken
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(&stream_id)
        {
            return false;
        }
        self.receivers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&stream_id)
            .is_some()
    }

    /// Ends a host-fed source pump. A body read through the engine bridge
    /// remains represented until the Gateway takes the returned remainder
    /// or the request ends, so a body put after a partial read still names
    /// the same host-fed stream.
    pub fn finish_host_fed_source(&self, stream_id: StreamId) {
        let engine_handoffs = self
            .engine_handoffs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !engine_handoffs.contains(&stream_id) {
            self.close_stream_contents(stream_id);
        }
    }

    /// Finishes an engine-side host-fed source. Once its terminal chunk is
    /// consumed, only the small ended/taken marks remain for duplicate-use
    /// decisions; the bounded channel and its metadata are released.
    pub fn finish_engine_host_fed_source(&self, stream_id: StreamId) {
        let _state = self
            .engine_handoffs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let was_taken = self
            .taken
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(&stream_id);
        let was_ended = self
            .host_fed_ended
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(&stream_id);
        let read_in_flight = self
            .reads_in_flight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(&stream_id);
        if !read_in_flight {
            self.forget_engine_host_fed_payload(stream_id, was_ended, was_taken);
        }
    }

    fn forget_engine_host_fed_payload(&self, stream_id: StreamId, ended: bool, taken: bool) {
        self.close_stream_contents(stream_id);
        if ended {
            self.host_fed_ended
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(stream_id);
        }
        if taken {
            self.taken
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(stream_id);
        }
    }

    /// Whether the guest consumed the host-fed stream's terminal chunk.
    pub fn host_fed_ended(&self, stream_id: StreamId) -> bool {
        self.host_fed_ended
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(&stream_id)
    }

    /// Whether a host-fed receiver was already handed away from this manager.
    pub fn was_taken(&self, stream_id: StreamId) -> bool {
        self.taken
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(&stream_id)
    }

    /// A guest cancelled a stream (patch 12). A host-fed stream the response
    /// did not take is closed for good, marked used (so patch 6 says it was
    /// read and never sends it back), and the body is not asked for: nothing
    /// is read from the client for it and no `100 Continue` goes out. A
    /// host-fed stream the response took belongs to the host: the cancel is
    /// ignored. Any other stream closes as before.
    pub fn cancel_stream(&self, stream_id: StreamId) {
        // A stream a call has taken, or holds while the host decides, is the
        // call's: no function the guest can reach ends it (patch 54).
        if self.is_given_to_call(stream_id) {
            return;
        }
        if !self.is_host_fed(stream_id) {
            self.close_stream(stream_id);
            return;
        }
        let taken = self
            .taken
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(&stream_id);
        if taken {
            return;
        }
        if let Some(read) = self
            .host_fed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_mut(&stream_id)
        {
            *read = true;
        }
        // A canceled file stand-in must wake the engine's lazy filler so it
        // can release the corresponding program-side body. The request body
        // remains unasked when canceled.
        if self.request_body() != Some(stream_id)
            && let Some(first_read) = self
                .first_reads
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&stream_id)
        {
            first_read.send_replace(true);
        }
        self.close_stream(stream_id);
    }

    /// Close and remove a stream
    ///
    /// Wakes the event loop, because this is how a guest still writing to the
    /// stream learns that nobody is reading it any more.
    ///
    /// The `senders` lock is held over the `receivers` removal, and a read
    /// that puts its receiver back takes the same lock before it checks the
    /// sender (patch 11): no interleaving of a read and this leaves a
    /// receiver in the map for a stream with no sender. Every lock here is
    /// poison-safe because this is reached from `RequestContext::drop`
    /// (Rust rule 4: no panic on the way out).
    ///
    /// A stream closed for good is forgotten by the manager: its `host_fed`
    /// mark and its `taken` mark go with its sender, its receiver and its
    /// metadata (patch 16). A body read to its end, cancelled, failed or
    /// sent to its end therefore leaves nothing in the manager — a request
    /// that gets a small file and reads it a thousand times holds a
    /// thousand ids' worth of nothing.
    pub fn close_stream(&self, stream_id: StreamId) {
        let mut engine_handoffs = self
            .engine_handoffs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.close_stream_contents(stream_id);
        engine_handoffs.remove(&stream_id);
    }

    /// Whether a call has taken the stream (`taken`), claims it (a host-fed
    /// one, [`StreamManager::claim_host_fed_for_call`]) or holds it while the
    /// host decides (a guest's own, [`StreamManager::hold_for_call`]).
    pub fn is_given_to_call(&self, stream_id: StreamId) -> bool {
        self.taken
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(&stream_id)
            || self
                .call_held
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .contains_key(&stream_id)
            || self
                .call_claims
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .contains_key(&stream_id)
    }

    /// A call names the guest's own stream as its body: until
    /// [`StreamManager::release_call_hold`], a cancel of it does nothing
    /// (patch 54). Counted: two calls may name one stream.
    pub fn hold_for_call(&self, stream_id: StreamId) {
        let mut held = self
            .call_held
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let count = held.entry(stream_id).or_insert(0);
        *count = count.saturating_add(1);
    }

    /// The host decided a call that held the stream (it took it, which
    /// marks it `taken`, or let it go).
    pub fn release_call_hold(&self, stream_id: StreamId) {
        let mut held = self
            .call_held
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(count) = held.get_mut(&stream_id) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                held.remove(&stream_id);
            }
        }
    }

    fn close_stream_contents(&self, stream_id: StreamId) {
        self.close_call_claim(stream_id);
        self.call_held
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&stream_id);
        let mut senders = self
            .senders
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        senders.remove(&stream_id);
        self.receivers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&stream_id);
        drop(senders);
        self.metadata
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&stream_id);
        self.host_fed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&stream_id);
        self.first_reads
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&stream_id);
        self.taken
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&stream_id);
        self.host_fed_ended
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&stream_id);
        self.reads_in_flight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&stream_id);
        self.ended
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&stream_id);

        self.waker.wake();
    }

    /// Get information about a stream (for debugging)
    pub fn get_stream_info(&self, stream_id: StreamId) -> Option<String> {
        self.metadata.lock().unwrap().get(&stream_id).cloned()
    }

    /// Clear all streams (used for context reuse between requests)
    pub fn clear(&self) {
        let mut engine_handoffs = self
            .engine_handoffs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        engine_handoffs.clear();
        self.close_call_claims(|_| false);
        self.call_held
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        self.senders.lock().unwrap().clear();
        self.receivers.lock().unwrap().clear();
        self.metadata.lock().unwrap().clear();
        self.host_fed.lock().unwrap().clear();
        self.first_reads
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        *self.host_response.lock().unwrap() = None;
        self.guest_streams.lock().unwrap().clear();
        self.guest_open.lock().unwrap().clear();
        self.taken.lock().unwrap().clear();
        self.host_fed_ended
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        self.reads_in_flight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        self.guest_reads
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        self.ended
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        // The request's body went with its streams; a reused context has
        // none until the host pumps the next request's (patch 15).
        *self.request_body.lock().unwrap() = None;
        self.request_body_changed.send_replace(None);
        // `asked` is not cleared here: it belongs to the request the host is
        // running (the host attaches one per request), and dropping it at a
        // reset would tell the host's body pump that nobody asked.
        // Reset next_id so stream IDs don't grow unbounded across reuses
        *self.next_id.lock().unwrap() = 1;
    }

    /// The channel on which this manager says that the guest (or the
    /// response) has asked for the host-fed body (patch 9): the host waits
    /// on the receiving half before it takes the first byte from the
    /// client.
    pub fn watch_asked(&self, asked: watch::Sender<bool>) {
        *self.asked.lock().unwrap() = Some(asked);
    }

    /// The host's precheck of a call's arguments (patch 17), attached per
    /// request before the event: asked by `__nativeBindingInvoke` with the
    /// call's binding name and the UTF-8 length of its JSON text, within
    /// the call's own bound, before anything of the call is copied or
    /// parsed.
    pub fn set_call_precheck(&self, precheck: call_args::Precheck) {
        *self
            .call_precheck
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(precheck);
    }

    /// Installs the exact-size reservation made after the pre-copy check.
    pub fn set_call_reservation(&self, reservation: call_args::Reservation) {
        *self
            .call_reservation
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(reservation);
    }

    /// Installs the handler for a reservation the native could not hand to
    /// the host before its inline poll ended.
    pub fn set_call_reservation_cancel(&self, cancel: call_args::CancelReservation) {
        *self
            .call_reservation_cancel
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(cancel);
    }

    /// Releases an exact-size reservation left in the native after a call's
    /// inline poll did not reach the host handler.
    pub fn cancel_call_reservation(&self, token: u64) {
        let cancel = self
            .call_reservation_cancel
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(cancel) = cancel {
            cancel(token);
        }
    }

    /// What the host's precheck says about a call of `utf8` bytes on the
    /// binding `binding`, or `None` when it says nothing (there is no
    /// request, no precheck, or the call may be held).
    pub fn call_precheck(&self, binding: &str, utf8: u64) -> Option<&'static str> {
        // The host's code is not run under the lock, and a lock another
        // thread poisoned is read all the same: this is called inside a V8
        // callback, where a panic cannot unwind.
        let precheck = self
            .call_precheck
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()?;
        precheck(binding, utf8)
    }

    /// Reserves the exact size of a call after it passed the pre-copy check.
    pub fn call_reservation(
        &self,
        binding: &str,
        size: u64,
    ) -> Result<Option<u64>, &'static str> {
        let reservation = self
            .call_reservation
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let Some(reservation) = reservation else {
            return Ok(None);
        };
        reservation(binding, size)
    }

    /// Watches for the request body's stream to be created by the runtime.
    /// The current value is included, so a prior creation cannot be missed.
    pub fn watch_request_body(&self) -> watch::Receiver<Option<StreamId>> {
        self.request_body_changed.subscribe()
    }

    /// Says that the host-fed body was asked for. Once set it stays set.
    fn mark_asked(&self) {
        if let Some(asked) = self.asked.lock().unwrap().as_ref() {
            asked.send_replace(true);
        }
    }

    /// Closes every host-fed stream the response did not take. Called when
    /// the request ends: the host's pump for such a body has nowhere to
    /// write and ends with it (patch 11). It is the response taking the
    /// stream that keeps it open, not the stream being out of the receivers
    /// map: a guest read still in flight at the request's end has taken the
    /// receiver out of the map without anyone to read what comes next.
    ///
    /// This runs from `RequestContext::drop`, so every lock here recovers a
    /// poisoned mutex instead of panicking (Rust rule 4).
    pub fn close_unread_host_fed(&self) {
        let ids: Vec<StreamId> = {
            let host_fed = self
                .host_fed
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            host_fed.keys().copied().collect()
        };
        for id in ids {
            let taken = self
                .taken
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .contains(&id);
            if !taken {
                self.close_stream(id);
            }
        }
    }

    /// Ends the request's streams, except the one already taken to send as
    /// its response body. That stream's sender remains available until the
    /// response pump closes it.
    pub fn end_except(&self, response_stream: Option<StreamId>) {
        let keep = |stream: &StreamId| Some(*stream) == response_stream;
        let mut engine_handoffs = self
            .engine_handoffs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        engine_handoffs.retain(keep);
        self.close_call_claims(keep);
        self.senders
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|stream, _| keep(stream));
        self.receivers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|stream, _| keep(stream));
        self.metadata
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|stream, _| keep(stream));
        self.host_fed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|stream, _| keep(stream));
        self.first_reads
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|stream, _| keep(stream));
        self.taken
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|stream| keep(stream));
        self.call_held
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|stream, _| keep(stream));
        self.host_fed_ended
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(keep);
        self.reads_in_flight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(keep);
        self.guest_streams
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        self.guest_open
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        *self
            .host_response
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        *self
            .request_body
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        self.request_body_changed.send_replace(None);
        self.waker.wake();
    }

    /// Refuses the stream past `most` of the guest's own open in this
    /// request (patch 8), and the one past [`MAX_GUEST_STREAMS_MADE`] made
    /// in it in all (patch 17).
    pub fn check_guest_stream(&self, most: usize) -> Result<(), String> {
        if self.guest_streams.lock().unwrap().len() >= MAX_GUEST_STREAMS_MADE {
            return Err(format!(
                "at most {MAX_GUEST_STREAMS_MADE} streams of its own may an Application make in one request: this one is one more"
            ));
        }
        // A stream counts while it is open (patch 17): one closed, or whose
        // reader has gone (a put that took it and ended), stops counting,
        // though its id stays the guest's own for the rest of the request.
        // One the guest ended that nobody read is still open: what was
        // written to it is still held.
        let mut open = self.guest_open.lock().unwrap();
        {
            let senders = self
                .senders
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            open.retain(|id| senders.get(id).is_some_and(|sender| !sender.is_closed()));
        }
        if open.len() >= most {
            return Err(format!(
                "at most {most} streams of its own may an Application have open towards the host in one request: this one is one more"
            ));
        }
        Ok(())
    }

    /// Notes a stream as the guest's own (patch 8, patch 12): the only ids
    /// its response natives may write to, end or fail.
    pub fn mark_guest_stream(&self, stream_id: StreamId) {
        self.guest_streams.lock().unwrap().insert(stream_id);
        self.guest_open.lock().unwrap().push(stream_id);
    }

    /// Whether `stream_id` is a stream the guest made itself with
    /// `__responseStreamCreate` in this request (patch 12).
    pub fn is_guest_stream(&self, stream_id: StreamId) -> bool {
        self.guest_streams.lock().unwrap().contains(&stream_id)
    }

    /// The request's own body's stream, when it has one (patch 15): the
    /// one stream whose reads and takings tell the host to read the body
    /// from the client. A file's body is not it.
    pub fn request_body(&self) -> Option<StreamId> {
        *self.request_body.lock().unwrap()
    }

    /// Whether `stream_id` is a stream the host feeds (patch 6).
    pub fn is_host_fed(&self, stream_id: StreamId) -> bool {
        self.host_fed.lock().unwrap().contains_key(&stream_id)
    }

    /// Marks a stream as one the host feeds (a request's body; later a
    /// file's), whose reads are noted for the response the guest may give
    /// back (patch 6).
    pub fn mark_host_fed(&self, stream_id: StreamId) {
        self.host_fed.lock().unwrap().insert(stream_id, false);
    }

    /// Whether `stream_id` is a host-fed stream, and whether the guest has
    /// read from it; `None` for any other stream.
    pub fn host_fed_read(&self, stream_id: StreamId) -> Option<bool> {
        self.host_fed.lock().unwrap().get(&stream_id).copied()
    }

    /// Watches for the first guest read of one host-fed stream. Taking a
    /// stream for the response or a host call does not signal this. Canceling
    /// a non-request stream wakes the watcher so the engine can release its
    /// program-side body without pulling it.
    pub fn watch_host_fed_read(
        &self,
        stream_id: StreamId,
    ) -> Option<watch::Receiver<bool>> {
        let host_fed = self
            .host_fed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let read = *host_fed.get(&stream_id)?;
        let (sender, receiver) = watch::channel(read);
        if !read {
            self.first_reads
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(stream_id, sender);
        }
        Some(receiver)
    }

    /// Says that the response's body is `stream_id`, when it is a host-fed
    /// stream: the host reads [`StreamManager::host_response`] after the
    /// event. Any other body leaves it `None`.
    pub fn note_host_response(&self, stream_id: StreamId) {
        let read = self.host_fed_read(stream_id);
        *self.host_response.lock().unwrap() =
            read.map(|read| HostResponse { read, id: stream_id });
    }

    /// The response's body, when it was a host-fed stream (patch 6).
    /// Marks that the answer's headers passed their bound (patch 56).
    pub fn note_answer_headers_past(&self) {
        self.answer_headers_past
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Whether the answer's headers passed their bound (patch 56).
    pub fn answer_headers_past(&self) -> bool {
        self.answer_headers_past
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Sets the most bytes a body the code made whole may have: past it,
    /// the answer is refused before its body is copied (patch 59).
    pub fn set_answer_body_bound(&self, bound: usize) {
        self.answer_body_bound
            .store(bound, std::sync::atomic::Ordering::SeqCst);
    }

    /// The bound [`StreamManager::set_answer_body_bound`] set (patch 59).
    pub fn answer_body_bound(&self) -> usize {
        self.answer_body_bound
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Marks that a body the code made whole passed its bound (patch 59).
    pub fn note_answer_body_past(&self) {
        self.answer_body_past
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Whether a body the code made whole passed its bound (patch 59).
    pub fn answer_body_past(&self) -> bool {
        self.answer_body_past
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    pub fn host_response(&self) -> Option<HostResponse> {
        *self.host_response.lock().unwrap()
    }

    /// Count active streams
    pub fn active_count(&self) -> usize {
        self.senders.lock().unwrap().len()
    }

    /// The sender of a stream, to wait for room in it.
    pub fn sender(&self, stream_id: StreamId) -> Option<mpsc::Sender<StreamChunk>> {
        self.senders.lock().unwrap().get(&stream_id).cloned()
    }

    /// Check if a stream has an active sender (not closed)
    pub fn has_sender(&self, stream_id: StreamId) -> bool {
        self.senders.lock().unwrap().contains_key(&stream_id)
    }

    /// Create a stream and spawn a pump task to forward data from a receiver.
    /// Returns the stream ID that can be passed to JavaScript.
    ///
    /// This is the standard way to bridge a Rust mpsc::Receiver<Result<Bytes, String>>
    /// (e.g., from a streaming HTTP request body) to a JavaScript ReadableStream.
    pub fn pump_request_body(
        self: &std::sync::Arc<Self>,
        rx: tokio::sync::mpsc::Receiver<Result<bytes::Bytes, String>>,
    ) -> Option<StreamId> {
        let stream_id = self.create_stream("request_body".to_string())?;
        // The request's body is the host's, not the guest's: a response that
        // gives it back unread is the host's to send (patch 6), and it is
        // the one stream whose reads and takings tell the host to read the
        // body from the client (patch 15).
        self.mark_host_fed(stream_id);
        *self.request_body.lock().unwrap() = Some(stream_id);
        self.request_body_changed.send_replace(Some(stream_id));
        let stream_manager = self.clone();

        tokio::spawn(async move {
            let mut rx = rx;

            while let Some(result) = rx.recv().await {
                match result {
                    Ok(bytes) => {
                        if stream_manager
                            .write_chunk(stream_id, StreamChunk::Data(bytes))
                            .await
                            .is_err()
                        {
                            // Stream closed by consumer
                            break;
                        }
                    }
                    Err(e) => {
                        let _ = stream_manager
                            .write_chunk(stream_id, StreamChunk::Error(e))
                            .await;
                        break;
                    }
                }
            }

            // Signal end of stream
            let _ = stream_manager
                .write_chunk(stream_id, StreamChunk::Done)
                .await;
        });

        Some(stream_id)
    }
}

impl Default for StreamManager {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_stream_manager_create() {
        let manager = StreamManager::new();
        let id = manager
            .create_stream("https://example.com".to_string())
            .expect("stream id available");

        assert_eq!(id, 1);
        assert_eq!(manager.active_count(), 1);

        // Write a chunk (now async)
        manager
            .write_chunk(id, StreamChunk::Data(Bytes::from("test")))
            .await
            .unwrap();

        // Read it using read_chunk
        let chunk = manager.read_chunk(id).await.unwrap();
        match chunk {
            StreamChunk::Data(data) => assert_eq!(data, Bytes::from("test")),
            _ => panic!("Expected data chunk"),
        }
    }

    #[tokio::test]
    async fn test_stream_manager_multiple_chunks() {
        let manager = StreamManager::new();
        let id = manager
            .create_stream("https://example.com".to_string())
            .expect("stream id available");

        // Write multiple chunks (now async)
        manager
            .write_chunk(id, StreamChunk::Data(Bytes::from("chunk1")))
            .await
            .unwrap();
        manager
            .write_chunk(id, StreamChunk::Data(Bytes::from("chunk2")))
            .await
            .unwrap();
        manager.write_chunk(id, StreamChunk::Done).await.unwrap();

        // Read them using read_chunk
        let chunk1 = manager.read_chunk(id).await.unwrap();
        let chunk2 = manager.read_chunk(id).await.unwrap();
        let done = manager.read_chunk(id).await.unwrap();

        match (chunk1, chunk2, done) {
            (StreamChunk::Data(d1), StreamChunk::Data(d2), StreamChunk::Done) => {
                assert_eq!(d1, Bytes::from("chunk1"));
                assert_eq!(d2, Bytes::from("chunk2"));
            }
            _ => panic!("Expected data chunks + done"),
        }
    }

    #[tokio::test]
    async fn test_stream_manager_close() {
        let manager = StreamManager::new();
        let id = manager
            .create_stream("https://example.com".to_string())
            .expect("stream id available");

        assert_eq!(manager.active_count(), 1);

        manager.close_stream(id);

        assert_eq!(manager.active_count(), 0);
    }

    #[tokio::test]
    async fn test_stream_info() {
        let manager = StreamManager::new();
        let id = manager
            .create_stream("https://api.example.com/data".to_string())
            .expect("stream id available");

        assert_eq!(
            manager.get_stream_info(id),
            Some("https://api.example.com/data".to_string())
        );
    }

    #[tokio::test]
    async fn test_backpressure() {
        // Create manager with small buffer to test backpressure
        let manager = StreamManager::with_high_water_mark(2);
        let id = manager
            .create_stream("https://example.com".to_string())
            .expect("stream id available");

        // Fill the buffer
        manager
            .write_chunk(id, StreamChunk::Data(Bytes::from("1")))
            .await
            .unwrap();
        manager
            .write_chunk(id, StreamChunk::Data(Bytes::from("2")))
            .await
            .unwrap();

        // try_write should fail when buffer is full
        let result = manager.try_write_chunk(id, StreamChunk::Data(Bytes::from("3")));
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("backpressure"));

        // Read one to free space
        let _ = manager.read_chunk(id).await.unwrap();

        // Now try_write should succeed
        let result = manager.try_write_chunk(id, StreamChunk::Data(Bytes::from("3")));
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn test_stream_ends_on_a_full_buffer() {
        let manager = StreamManager::with_high_water_mark(2);
        let id = manager
            .create_stream("https://example.com".to_string())
            .expect("stream id available");

        manager
            .try_write_chunk(id, StreamChunk::Data(Bytes::from("1")))
            .unwrap();
        manager
            .try_write_chunk(id, StreamChunk::Data(Bytes::from("2")))
            .unwrap();

        // Full for data, still open for the marker that ends the stream.
        assert!(
            manager
                .try_write_chunk(id, StreamChunk::Data(Bytes::from("3")))
                .is_err()
        );
        manager.try_write_chunk(id, StreamChunk::Done).unwrap();

        assert!(matches!(
            manager.read_chunk(id).await.unwrap(),
            StreamChunk::Data(_)
        ));
        assert!(matches!(
            manager.read_chunk(id).await.unwrap(),
            StreamChunk::Data(_)
        ));
        assert!(matches!(
            manager.read_chunk(id).await.unwrap(),
            StreamChunk::Done
        ));
    }

    #[tokio::test]
    async fn test_stream_errors_on_a_full_buffer() {
        let manager = StreamManager::with_high_water_mark(1);
        let id = manager
            .create_stream("https://example.com".to_string())
            .expect("stream id available");

        manager
            .try_write_chunk(id, StreamChunk::Data(Bytes::from("1")))
            .unwrap();
        manager
            .try_write_chunk(id, StreamChunk::Error("boom".to_string()))
            .unwrap();

        assert!(matches!(
            manager.read_chunk(id).await.unwrap(),
            StreamChunk::Data(_)
        ));

        match manager.read_chunk(id).await.unwrap() {
            StreamChunk::Error(message) => assert_eq!(message, "boom"),
            other => panic!("expected an error chunk, got {other:?}"),
        }
    }
}
