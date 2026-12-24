use super::super::SchedulerMessage;
use super::super::timer_table::{self, TimerTable};
use super::state::TimerState;
use crate::v8_helpers::throw_range_error;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use v8;

// Native timer functions using glue_v8 macro.
//
// Patched (vendor/VENDORED.md, patch 60): a set and a clear change the
// request's one table of timers (`TimerTable`) here, inside the code's call,
// and send nothing; the scheduler reads the table. A set that would make one
// more than `timer_table::MAX_TIMERS` pending throws a `RangeError` and sets
// nothing, so the two that set are not `fast` (a fast call cannot throw).

/// Sets timer `id` in the table, or throws the `RangeError` of the bound.
fn set_timer(scope: &mut v8::PinScope, state: &TimerState, id: u64, delay: u64, every: bool) {
    let delay = Duration::from_millis(delay);
    if state.timers.set(id, delay, every.then_some(delay)).is_err() {
        throw_range_error(scope, timer_table::FULL_MESSAGE);
    }
}

#[glue_v8::method(state = Rc<TimerState>)]
fn native_schedule_timeout(scope: &mut v8::PinScope, state: &Rc<TimerState>, id: u64, delay: u64) {
    set_timer(scope, state, id, delay, false);
}

#[glue_v8::method(state = Rc<TimerState>)]
fn native_schedule_interval(
    scope: &mut v8::PinScope,
    state: &Rc<TimerState>,
    id: u64,
    interval: u64,
) {
    set_timer(scope, state, id, interval, true);
}

/// Waits for room in a stream the guest made, then fires timer `id`.
///
/// Only a stream the guest made itself may be waited on
/// (vendor/VENDORED.md, patch 12): the scheduler's wait closes the stream
/// when the request is cancelled, which for the request's body (a host-fed
/// stream) would cut a body the host is sending. A call naming any other
/// stream throws, and nothing is waited on or closed. Not `fast`: the
/// refusal has to throw into the guest, and a fast call cannot.
///
/// Patched (vendor/VENDORED.md, patch 60): one wait at a time for each
/// stream. A second while one is under way throws a `RangeError` and sends
/// nothing, so the waits that can be queued are at most one for each stream
/// the request made (16,384, patch 8). Neither the runtime's pump nor the
/// platform's ever waits twice on one stream: each stream has one writer,
/// which waits, then writes.
#[glue_v8::method(state = Rc<TimerState>)]
fn native_schedule_writable(
    scope: &mut v8::PinScope,
    state: &Rc<TimerState>,
    id: u64,
    stream_id: u64,
) -> Result<(), String> {
    if !state.manager.is_guest_stream(stream_id) {
        return Err(format!(
            "waiting for room in stream {stream_id}: it is not a stream this Application made with __responseStreamCreate in this request"
        ));
    }
    if !state.timers.begin_writable(stream_id) {
        throw_range_error(
            scope,
            &format!("waiting for room in stream {stream_id}: a wait for it is under way"),
        );
        return Ok(());
    }
    let _ = state
        .scheduler_tx
        .send(SchedulerMessage::ScheduleWritable(id, stream_id));
    Ok(())
}

/// Takes timer `id` out of the table, if it is pending; nothing otherwise
/// (patch 60).
#[glue_v8::method(fast, state = Rc<TimerState>)]
fn native_clear_timer(state: &Rc<TimerState>, id: u64) {
    state.timers.clear(id);
}

pub fn setup_timers(
    scope: &mut v8::PinScope,
    scheduler_tx: mpsc::UnboundedSender<SchedulerMessage>,
    manager: std::sync::Arc<super::super::stream_manager::StreamManager>,
    timers: Arc<TimerTable>,
) {
    // Create state for timer functions
    let state = Rc::new(TimerState {
        scheduler_tx: scheduler_tx.clone(),
        manager,
        timers,
    });

    // Keeps the Rc alive for the context; the templates below only borrow it.
    crate::context_slots::set(scope, state.clone());

    // Register native functions using Fast API templates
    let schedule_timeout_fn = native_schedule_timeout_v8_template(scope, &state)
        .get_function(scope)
        .unwrap();
    let schedule_interval_fn = native_schedule_interval_v8_template(scope, &state)
        .get_function(scope)
        .unwrap();
    let clear_timer_fn = native_clear_timer_v8_template(scope, &state)
        .get_function(scope)
        .unwrap();
    let schedule_writable_fn = native_schedule_writable_v8_template(scope, &state)
        .get_function(scope)
        .unwrap();

    register_fn!(scope, "__nativeScheduleTimeout", schedule_timeout_fn);
    register_fn!(scope, "__nativeScheduleInterval", schedule_interval_fn);
    register_fn!(scope, "__nativeClearTimer", clear_timer_fn);
    register_fn!(scope, "__nativeScheduleWritable", schedule_writable_fn);

    // JavaScript timer wrappers
    exec_js!(
        scope,
        r#"
        globalThis.__timerCallbacks = new Map();
        globalThis.__nextTimerId = 1;
        globalThis.__intervalIds = new Set();

        // Coerce a delay/timeout to a non-negative integer (ms), per the HTML spec.
        // The native scheduler args are u64; passing a float, negative, NaN or
        // non-numeric value would fail serde_v8 conversion and throw.
        function __coerceDelay(delay) {
            delay = Number(delay);
            return Number.isFinite(delay) && delay > 0 ? Math.trunc(delay) : 0;
        }

        // A timer runs in the async context of the code that set it.
        function __inSettingFrame(callback, args) {
            const frame = globalThis.__ow.asyncContextGet();

            return () => {
                const previous = globalThis.__ow.asyncContextGet();
                globalThis.__ow.asyncContextSet(frame);

                try {
                    callback(...args);
                } finally {
                    globalThis.__ow.asyncContextSet(previous);
                }
            };
        }

        globalThis.setTimeout = function(callback, delay, ...args) {
            const id = globalThis.__nextTimerId++;
            const run = __inSettingFrame(callback, args);
            __nativeScheduleTimeout(id, __coerceDelay(delay));
            globalThis.__timerCallbacks.set(id, run);
            return id;
        };

        globalThis.setInterval = function(callback, interval, ...args) {
            const id = globalThis.__nextTimerId++;
            const run = __inSettingFrame(callback, args);
            __nativeScheduleInterval(id, __coerceDelay(interval));
            globalThis.__timerCallbacks.set(id, run);
            globalThis.__intervalIds.add(id);
            return id;
        };

        globalThis.clearTimeout = function(id) {
            // Per the HTML spec, clearing an unknown/invalid id is a no-op.
            // Guard before the native call, whose arg is u64 (undefined/NaN/negative
            // would otherwise throw a serde_v8 conversion error).
            id = Number(id);
            if (!Number.isInteger(id) || id < 0) {
                return;
            }
            globalThis.__timerCallbacks.delete(id);
            globalThis.__intervalIds.delete(id);
            __nativeClearTimer(id);
        };

        globalThis.clearInterval = globalThis.clearTimeout;

        globalThis.queueMicrotask = function queueMicrotask(callback) {
            // then() ignores an argument it cannot call, so the refusal has to
            // happen here or it never happens at all.
            if (typeof callback !== 'function') {
                throw new TypeError('queueMicrotask expects a function');
            }

            Promise.resolve().then(callback);
        };

        globalThis.__executeTimer = function(id) {
            const callback = globalThis.__timerCallbacks.get(id);
            if (callback) {
                callback();
                if (!globalThis.__intervalIds.has(id)) {
                    globalThis.__timerCallbacks.delete(id);
                }
            }
        };
    "#
    );
}
