use super::super::{CallbackId, SchedulerMessage, stream_manager};
use openworkers_core::{LogLevel, WebSocketId};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use tokio::sync::mpsc;
use v8;

/// Callback for sending log messages directly (bypasses scheduler)
pub type LogCallback = Arc<dyn Fn(LogLevel, String) + Send + Sync>;

/// Shared state for timer callbacks
#[derive(Clone)]
pub struct TimerState {
    pub scheduler_tx: mpsc::UnboundedSender<SchedulerMessage>,
    /// The streams themselves: waiting for room in one is only for a stream
    /// the guest made, refused here inside the guest's call
    /// (vendor/VENDORED.md, patch 12).
    pub manager: std::sync::Arc<super::super::stream_manager::StreamManager>,
    /// The request's one table of timers (vendor/VENDORED.md, patch 60)
    pub timers: Arc<super::super::timer_table::TimerTable>,
}

/// State for console logging (bypasses scheduler, uses direct callback)
#[derive(Clone)]
pub struct ConsoleState {
    pub log_callback: LogCallback,
}

/// Shared state for fetch callbacks
///
/// Uses Rc<RefCell<...>> instead of Arc<Mutex<...>> because V8's Global<Function>
/// is not thread-safe, so we only access these from a single thread.
#[derive(Clone)]
pub struct FetchState {
    pub scheduler_tx: mpsc::UnboundedSender<SchedulerMessage>,
    pub callbacks: Rc<RefCell<HashMap<CallbackId, v8::Global<v8::Function>>>>,
    pub error_callbacks: Rc<RefCell<HashMap<CallbackId, v8::Global<v8::Function>>>>,
    pub next_id: Rc<RefCell<CallbackId>>,
    /// The bytes of the frames of a Durable Object that wait in its queue
    pub frames: Arc<std::sync::atomic::AtomicUsize>,
    /// The host, which fetch and invoke enter inside the guest's call
    pub ops: openworkers_core::OperationsHandle,
    /// Calls settled inline since the event loop last polled
    #[cfg(feature = "invoke")]
    pub inline_calls: Rc<std::cell::Cell<u32>>,
}

/// Shared state for stream read callbacks (same pattern as FetchState)
#[derive(Clone)]
pub struct StreamState {
    pub scheduler_tx: mpsc::UnboundedSender<SchedulerMessage>,
    pub callbacks: Rc<RefCell<HashMap<CallbackId, v8::Global<v8::Function>>>>,
    pub next_id: Rc<RefCell<CallbackId>>,
    /// The streams themselves: a cancel acts on them now, inside the guest's
    /// call, so that a body cancelled and then given back is never taken for
    /// sending (vendor/VENDORED.md, patch 12).
    pub manager: std::sync::Arc<super::super::stream_manager::StreamManager>,
}

/// State for response streaming operations
#[derive(Clone)]
pub struct ResponseStreamState {
    pub manager: Arc<stream_manager::StreamManager>,
}

/// State for WebSocket event callbacks (message, close, error dispatchers).
///
/// Indexed by WebSocketId (not CallbackId) because these are persistent
/// for the lifetime of the connection, unlike fetch callbacks which are one-shot.
///
/// Connect resolve/reject callbacks reuse FetchState (same CallbackId pattern).
#[derive(Clone)]
pub struct WebSocketEventState {
    pub callbacks: Rc<RefCell<HashMap<WebSocketId, v8::Global<v8::Function>>>>,
}

/// State for performance.now() timing
#[derive(Clone)]
pub struct PerformanceState {
    pub start: std::time::Instant,
}
