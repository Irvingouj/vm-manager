//! Shared execution helpers for Worker and ExecutionContext
//!
//! This module contains helper functions and types used by both Worker and
//! ExecutionContext for task execution, event loop management, and response handling.

use crate::runtime::stream_manager::{StreamChunk, StreamManager};
use openworkers_core::{
    HttpResponse, RequestBody, ResponseBody, TaskInit, TaskSource, WebSocketId,
};
use std::collections::HashMap;
use std::sync::Arc;
use v8;

/// Condition to check for exiting the event loop, read from the handle
/// src/js/dispatch.js answers for the event in flight.
#[derive(Debug, Clone, Copy)]
pub enum EventLoopExit {
    /// `answer` is fulfilled: the Response, or the task result
    ResponseReady,
    /// `done` is fulfilled: the answer and every waitUntil promise
    HandlerComplete,
    /// `streamed` is fulfilled: the response body is out
    StreamsComplete,
    /// `done` and `streamed` are both fulfilled
    FullyComplete,
    /// The socket of the upgrade is closed
    SocketClosed,
}

/// Optional abort handling configuration for event loop.
///
/// When enabled, the event loop will:
/// 1. Detect client disconnects via stream_manager
/// 2. Signal the disconnect to JS via __signalClientDisconnect
/// 3. Allow a grace period for JS to react before force-exiting
#[derive(Clone)]
pub struct AbortConfig {
    /// Grace period after signaling abort before force-exit
    pub grace_period: tokio::time::Duration,
}

impl AbortConfig {
    pub fn new(grace_period_ms: u64) -> Self {
        Self {
            grace_period: tokio::time::Duration::from_millis(grace_period_ms),
        }
    }
}

impl Default for AbortConfig {
    fn default() -> Self {
        Self::new(100) // 100ms grace period
    }
}

/// The state of the promise the handle holds under `name`. dispatch.js sets
/// all three, so `None` means the handle is not one of its own.
fn promise_state(
    scope: &mut v8::ContextScope<v8::HandleScope>,
    handle: v8::Local<v8::Object>,
    name: &str,
) -> Option<v8::PromiseState> {
    let key = v8::String::new(scope, name).unwrap();
    let value = handle.get(scope, key.into())?;

    v8::Local::<v8::Promise>::try_from(value)
        .ok()
        .map(|promise| promise.state())
}

/// A promise of the handle that no longer waits. dispatch.js fulfils every
/// one; a rejection counts as settled, so a fault in the glue ends the wait
/// instead of holding it to the wall clock.
fn settled(
    scope: &mut v8::ContextScope<v8::HandleScope>,
    handle: v8::Local<v8::Object>,
    name: &str,
) -> bool {
    !matches!(
        promise_state(scope, handle, name),
        Some(v8::PromiseState::Pending)
    )
}

/// Whether `condition` holds for the event in flight. With no event in
/// flight there is nothing to wait for.
pub fn check_exit_condition(
    scope: &mut v8::ContextScope<v8::HandleScope>,
    handle: Option<v8::Local<v8::Object>>,
    condition: EventLoopExit,
) -> bool {
    let Some(handle) = handle else {
        return true;
    };

    match condition {
        EventLoopExit::ResponseReady => settled(scope, handle, "answer"),
        EventLoopExit::HandlerComplete => settled(scope, handle, "done"),
        EventLoopExit::StreamsComplete => settled(scope, handle, "streamed"),
        EventLoopExit::FullyComplete => {
            settled(scope, handle, "done") && settled(scope, handle, "streamed")
        }
        // No promise of the handle follows the socket
        EventLoopExit::SocketClosed => true,
    }
}

/// Whether the event is done, and whether its response body is still going
/// out.
pub fn get_completion_state(
    scope: &mut v8::ContextScope<v8::HandleScope>,
    handle: Option<v8::Local<v8::Object>>,
) -> (bool, bool) {
    let Some(handle) = handle else {
        return (true, false);
    };

    (
        settled(scope, handle, "done"),
        !settled(scope, handle, "streamed"),
    )
}

/// The Response the handle answered, once it has.
fn answered_response<'s>(
    scope: &mut v8::ContextScope<'_, 's, v8::HandleScope>,
    handle: v8::Local<v8::Object>,
) -> Option<v8::Local<'s, v8::Object>> {
    let key = v8::String::new(scope, "answer").unwrap();
    let value = handle.get(scope, key.into())?;
    let promise = v8::Local::<v8::Promise>::try_from(value).ok()?;

    if promise.state() != v8::PromiseState::Fulfilled {
        return None;
    }

    promise.result(scope).to_object(scope)
}

/// How a fetch listener called respondWith, in the two ways the dispatch
/// accepts and the Service Worker spec refuses (wintertc js/dispatch.js).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ListenerMarks {
    /// respondWith ran after the listener returned
    pub late: bool,
    /// respondWith ran after an async listener's promise had settled
    pub after_settle: bool,
}

impl ListenerMarks {
    pub fn any(&self) -> bool {
        self.late || self.after_settle
    }
}

/// The pair whose client end the answered Response hands over, from
/// `new Response(null, { status: 101, webSocket: client })`.
pub fn read_response_socket(
    scope: &mut v8::ContextScope<v8::HandleScope>,
    handle: Option<v8::Local<v8::Object>>,
) -> Option<WebSocketId> {
    let response = answered_response(scope, handle?)?;
    let key = v8::String::new(scope, "webSocket").unwrap();
    let client = response.get(scope, key.into())?.to_object(scope)?;
    let key = v8::String::new(scope, "_pairId").unwrap();
    let id = client.get(scope, key.into())?;

    id.is_number()
        .then(|| id.number_value(scope))
        .flatten()
        .map(|id| id as WebSocketId)
}

/// The marks the dispatch left on the handle of an answered fetch.
pub fn read_marks(
    scope: &mut v8::ContextScope<v8::HandleScope>,
    handle: Option<v8::Local<v8::Object>>,
) -> ListenerMarks {
    let Some(handle) = handle else {
        return ListenerMarks::default();
    };

    let key = v8::String::new(scope, "marks").unwrap();
    let Some(marks) = handle
        .get(scope, key.into())
        .and_then(|value| v8::Local::<v8::Object>::try_from(value).ok())
    else {
        return ListenerMarks::default();
    };

    let flag = |name: &str| {
        let key = v8::String::new(scope, name).unwrap();

        marks
            .get(scope, key.into())
            .is_some_and(|value| value.is_true())
    };

    ListenerMarks {
        late: flag("late"),
        after_settle: flag("afterSettle"),
    }
}

/// The id of the stream the response body goes out on, if it streams.
///
/// The reads are the code's and may throw; a throw is swallowed here (the
/// answer's own read reports it, with the reason) and the exception is cleared
/// with the `TryCatch`, so the event loop never goes on with one pending.
pub fn get_response_stream_id(
    scope: &mut v8::ContextScope<v8::HandleScope>,
    handle: Option<v8::Local<v8::Object>>,
) -> Option<u64> {
    use std::pin::pin;

    let tc = pin!(v8::TryCatch::new(scope));
    let mut tc = tc.init();
    let id = response_stream_id(&mut tc, handle);

    if tc.has_terminated() {
        tc.rethrow();
    }

    id
}

/// The response's `_responseStreamId`, read once.
fn response_stream_id(
    scope: &mut v8::PinScope,
    handle: Option<v8::Local<v8::Object>>,
) -> Option<u64> {
    let key = v8::String::new(scope, "answer").unwrap();
    let value = handle?.get(scope, key.into())?;
    let promise = v8::Local::<v8::Promise>::try_from(value).ok()?;

    if promise.state() != v8::PromiseState::Fulfilled {
        return None;
    }

    let response = promise.result(scope).to_object(scope)?;
    let key = v8::String::new(scope, "_responseStreamId").unwrap();
    let id = response.get(scope, key.into())?;

    if id.is_undefined() || id.is_null() {
        return None;
    }

    // One rule for this read, here and in the answer's own: a stream id is a
    // uint32, and nothing else converts (`uint32_value` on an object would run
    // its `valueOf`).
    if !id.is_uint32() {
        return None;
    }

    id.uint32_value(scope).map(u64::from)
}

/// The most headers one answer may have, and the most bytes of their names and
/// values together (blackbox/CONTRACT.md, "The answer is read with a bound
/// too"). One header the surface itself added — the content type a `Response`
/// infers from its body — does not count: the bound is on what the code set.
pub const MAX_ANSWER_HEADERS: usize = 100;
pub const MAX_ANSWER_HEADER_BYTES: usize = 64 * 1024;

/// Why an answer's headers were not taken (vendor/VENDORED.md, patch 56):
/// past the bound, which the host is told by a mark of its own
/// ([`crate::runtime::stream_manager::StreamManager::answer_headers_past`]),
/// or not readable.
enum AnswerHeaders {
    Past(String),
    Unreadable(String),
}

impl From<String> for AnswerHeaders {
    fn from(text: String) -> Self {
        Self::Unreadable(text)
    }
}

/// The one header name the surface adds on the code's behalf: the content type
/// it infers from the body. Only this name, and only with one short string as
/// its value, may be sent without counting (blackbox/CONTRACT.md, "The answer
/// is read with a bound too": the bound is on what the code set).
const INFERRED_HEADER: &str = "content-type";

/// The headers one answer may have, counted while they are read so that
/// nothing past the bound is copied.
#[derive(Default)]
struct HeaderBudget {
    headers: Vec<(String, String)>,
    /// The bytes of the counted headers' names and values.
    bytes: usize,
}

impl HeaderBudget {
    /// One header, its size decided before anything is copied to the host: the
    /// two strings' UTF-8 lengths are asked of V8 first, and past either bound
    /// the answer is refused with the lengths and nothing of the value.
    fn push(
        &mut self,
        scope: &mut v8::PinScope,
        name: v8::Local<v8::String>,
        value: v8::Local<v8::String>,
        counted: bool,
    ) -> Result<(), AnswerHeaders> {
        let name_len = name.utf8_length(scope);
        let value_len = value.utf8_length(scope);

        if counted {
            if self.headers.len() + 1 > MAX_ANSWER_HEADERS {
                return Err(AnswerHeaders::Past(format!(
                    "the answer has more than {MAX_ANSWER_HEADERS} headers"
                )));
            }

            let held = self
                .bytes
                .saturating_add(name_len)
                .saturating_add(value_len);

            if held > MAX_ANSWER_HEADER_BYTES {
                return Err(AnswerHeaders::Past(format!(
                    "the answer's headers are more than {MAX_ANSWER_HEADER_BYTES} bytes (this one: a name of {name_len} bytes and a value of {value_len})"
                )));
            }

            self.bytes = held;
        }

        self.headers.push((
            name.to_rust_string_lossy(scope),
            value.to_rust_string_lossy(scope),
        ));

        Ok(())
    }
}

/// The one header name the answer says the surface inferred, read as the
/// contract allows: at most one name, of at most the name bound, and only the
/// content type the surface infers. Any other shape is the answer's refusal —
/// nothing the host reads of an answer is uncounted.
fn inferred_header<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    resp_obj: v8::Local<v8::Object>,
) -> Result<Option<v8::Local<'s, v8::String>>, String> {
    let key = v8::String::new(scope, "_inferredHeaders").unwrap();
    let Some(value) = resp_obj.get(scope, key.into()) else {
        return Err("the answer's inferred headers could not be read".to_string());
    };

    if value.is_null_or_undefined() {
        return Ok(None);
    }

    let Ok(names) = v8::Local::<v8::Array>::try_from(value) else {
        return Err("the answer's inferred headers are not a list".to_string());
    };

    // An array's length is a property read like any other: a Proxy's trap may
    // throw, and its `Array::length` would answer 0 with the exception pending.
    let length_key = v8::String::new(scope, "length").unwrap();
    let Some(length) = names.get(scope, length_key.into()) else {
        return Err("the answer's inferred headers could not be read".to_string());
    };
    let Some(length) = length.uint32_value(scope) else {
        return Err("the answer's inferred headers could not be read".to_string());
    };

    if length == 0 {
        return Ok(None);
    }

    if length > 1 {
        return Err(format!(
            "the answer names {length} inferred headers; the surface adds at most one"
        ));
    }

    let Some(name) = names.get_index(scope, 0) else {
        return Err("the answer's inferred header name could not be read".to_string());
    };

    if !name.is_string() {
        return Err("the answer's inferred header name is not a string".to_string());
    }

    let Ok(name) = v8::Local::<v8::String>::try_from(name) else {
        return Err("the answer's inferred header name is not a string".to_string());
    };

    let name_len = name.utf8_length(scope);

    if name_len > crate::v8_helpers::MAX_NAME_BYTES {
        return Err(format!(
            "the answer's inferred header name is {name_len} bytes, past the {} a name may have",
            crate::v8_helpers::MAX_NAME_BYTES
        ));
    }

    if name.to_rust_string_lossy(scope) != INFERRED_HEADER {
        return Err("the answer names an inferred header the surface does not add".to_string());
    }

    Ok(Some(name))
}

/// The headers of an answered `Response`, read with a bound and fallibly.
///
/// Headers can be either a `Headers` instance (with internal `_map`:
/// `Map<string, string | string[]>`) or a plain object with string
/// properties. Every read runs the code's own code (a getter, a `Proxy` trap,
/// a `toString`), so every read may throw; a throw or a value that cannot be
/// read is the answer's refusal, never a value swallowed while an exception is
/// pending (blackbox/CONTRACT.md, "The answer is read with a bound too").
fn extract_headers(
    scope: &mut v8::PinScope,
    resp_obj: v8::Local<v8::Object>,
) -> Result<Vec<(String, String)>, AnswerHeaders> {
    let unreadable = |what: &str| format!("the answer's {what} could not be read");

    let inferred = inferred_header(scope, resp_obj)?;

    let headers_key = v8::String::new(scope, "headers").unwrap();
    let Some(headers_val) = resp_obj.get(scope, headers_key.into()) else {
        return Err(unreadable("headers").into());
    };

    if headers_val.is_null_or_undefined() {
        return Ok(Vec::new());
    }

    let Some(headers_obj) = headers_val.to_object(scope) else {
        return Err(unreadable("headers").into());
    };

    // Check if this is a Headers instance (has _map)
    let map_key = v8::String::new(scope, "_map").unwrap();

    let Some(map_val) = headers_obj.get(scope, map_key.into()) else {
        return Err(unreadable("headers").into());
    };

    if let Ok(map_obj) = v8::Local::<v8::Map>::try_from(map_val) {
        // Headers instance - iterate over _map
        let entries = map_obj.as_array(scope);
        let len = entries.length();
        let mut at = 0;
        let mut budget = HeaderBudget::default();
        // The one header that may go uncounted is taken at most once: many
        // keys can stringify to the same name, and each of them would otherwise
        // be sent without counting (blackbox/CONTRACT.md, "The answer is read
        // with a bound too": the bound is on what the code set).
        let mut inferred_taken = false;

        while at + 1 < len {
            let Some(key_val) = entries.get_index(scope, at) else {
                return Err(unreadable("header name").into());
            };
            let Some(val_val) = entries.get_index(scope, at + 1) else {
                return Err(unreadable("header value").into());
            };
            let Some(key_str) = key_val.to_string(scope) else {
                return Err(unreadable("header name").into());
            };
            // The surface's inferred content type: the one header that is sent
            // without counting, when its key is a string, its value is one
            // short string (below), and it has not been taken yet.
            let may_be_inferred = !inferred_taken
                && key_val.is_string()
                && inferred.is_some_and(|name| key_str.strict_equals(name.into()));

            // Check if value is an array (for special headers like set-cookie)
            if let Ok(arr) = v8::Local::<v8::Array>::try_from(val_val) {
                // Value is an array - push each element as a separate header,
                // and none of them uncounted: a value's elements are the code's.
                for j in 0..arr.length() {
                    let Some(elem) = arr.get_index(scope, j) else {
                        return Err(unreadable("header value").into());
                    };
                    let Some(elem_str) = elem.to_string(scope) else {
                        return Err(unreadable("header value").into());
                    };
                    budget.push(scope, key_str, elem_str, true)?;
                }
            } else {
                let Some(val_str) = val_val.to_string(scope) else {
                    return Err(unreadable("header value").into());
                };
                // One short string may go uncounted, once; anything else
                // counts.
                let short_string = val_val.is_string()
                    && v8::Local::<v8::String>::try_from(val_str)
                        .is_ok_and(|value| value.utf8_length(scope) <= crate::v8_helpers::MAX_NAME_BYTES);
                let counted = !(may_be_inferred && short_string);

                if !counted {
                    inferred_taken = true;
                }

                budget.push(scope, key_str, val_str, counted)?;
            }

            at += 2; // Map.as_array returns [key, value, key, value, ...]
        }

        return Ok(budget.headers);
    }

    // Plain object - use property iteration
    let Some(props) = headers_obj.get_own_property_names(scope, Default::default()) else {
        return Err(unreadable("headers").into());
    };
    let mut budget = HeaderBudget::default();

    for at in 0..props.length() {
        let Some(key_val) = props.get_index(scope, at) else {
            return Err(unreadable("header name").into());
        };
        let Some(key_str) = key_val.to_string(scope) else {
            return Err(unreadable("header name").into());
        };
        let Some(val) = headers_obj.get(scope, key_val) else {
            return Err(unreadable("header value").into());
        };
        let Some(val_str) = val.to_string(scope) else {
            return Err(unreadable("header value").into());
        };
        budget.push(scope, key_str, val_str, true)?;
    }

    Ok(budget.headers)
}

/// Tells the event in flight that the client hung up, so a streaming body
/// stops.
pub fn signal_client_disconnect(
    scope: &mut v8::ContextScope<v8::HandleScope>,
    handle: Option<v8::Local<v8::Object>>,
) {
    let Some(handle) = handle else {
        return;
    };

    let key = v8::String::new(scope, "disconnect").unwrap();

    if let Some(value) = handle.get(scope, key.into())
        && let Ok(disconnect) = v8::Local::<v8::Function>::try_from(value)
    {
        disconnect.call(scope, handle.into(), &[]);
    }
}

/// Calls `dispatch[name](argument)` and keeps the handle it answers.
fn dispatch(
    scope: &mut v8::ContextScope<v8::HandleScope>,
    dispatch: &v8::Global<v8::Object>,
    name: &str,
    argument: v8::Local<v8::Value>,
) -> Result<v8::Global<v8::Object>, String> {
    let dispatch = v8::Local::new(scope, dispatch);
    let key = v8::String::new(scope, name).unwrap();
    let function = dispatch
        .get(scope, key.into())
        .and_then(|value| v8::Local::<v8::Function>::try_from(value).ok())
        .expect("dispatch.js answers { fetch, task }");

    // The event starts with no async context, whatever the last one left
    crate::runtime::bindings::clear_async_context(scope);

    // None means V8 was terminated (CPU or wall-clock limit)
    let handle = function
        .call(scope, dispatch.into(), &[argument])
        .ok_or("Execution terminated")?;
    let handle = handle
        .to_object(scope)
        .expect("dispatch.js answers an object for every event");

    // The dispatch lasts through the microtask checkpoint after the call, so
    // a respondWith from a microtask is in time (Service Worker spec).
    scope.perform_microtask_checkpoint();

    let key = v8::String::new(scope, "endDispatch").unwrap();

    if let Some(value) = handle.get(scope, key.into())
        && let Ok(end_dispatch) = v8::Local::<v8::Function>::try_from(value)
    {
        end_dispatch
            .call(scope, handle.into(), &[])
            .ok_or("Execution terminated")?;
    }

    Ok(v8::Global::new(scope, handle))
}

/// Hands a task to the guest with the event it reads: `taskId`, `attempt`,
/// `payload`, and `scheduledTime` with `cron` when a schedule fired the task.
pub fn trigger_task_handler(
    scope: &mut v8::ContextScope<v8::HandleScope>,
    dispatcher: &v8::Global<v8::Object>,
    task: &TaskInit,
) -> Result<v8::Global<v8::Object>, String> {
    let event = v8::Object::new(scope);
    set_task_fields(scope, event, task);

    dispatch(scope, dispatcher, "task", event.into())
}

/// The task result the handle answered: what the guest returned, or the
/// error that stopped it.
pub fn read_task_result(
    scope: &mut v8::ContextScope<v8::HandleScope>,
    handle: Option<v8::Local<v8::Object>>,
) -> openworkers_core::TaskResult {
    let result = handle.and_then(|handle| {
        let key = v8::String::new(scope, "done").unwrap();
        let value = handle.get(scope, key.into())?;
        let promise = v8::Local::<v8::Promise>::try_from(value).ok()?;

        (promise.state() == v8::PromiseState::Fulfilled)
            .then(|| promise.result(scope))?
            .to_object(scope)
    });

    let Some(result) = result else {
        return openworkers_core::TaskResult::err("the task gave no result");
    };

    let key = v8::String::new(scope, "success").unwrap();
    let success = result
        .get(scope, key.into())
        .map(|value| value.is_true())
        .unwrap_or(false);

    let key = v8::String::new(scope, "data").unwrap();
    let data = result.get(scope, key.into()).and_then(|value| {
        if value.is_undefined() || value.is_null() {
            return None;
        }

        let json = v8::json::stringify(scope, value)?.to_rust_string_lossy(scope);
        serde_json::from_str(&json).ok()
    });

    let key = v8::String::new(scope, "error").unwrap();
    let error = result.get(scope, key.into()).and_then(|value| {
        (!value.is_undefined() && !value.is_null()).then(|| value.to_rust_string_lossy(scope))
    });

    openworkers_core::TaskResult {
        success,
        data,
        error,
    }
}

fn set_task_fields(
    scope: &mut v8::ContextScope<v8::HandleScope>,
    event: v8::Local<v8::Object>,
    task: &TaskInit,
) {
    let key = v8::String::new(scope, "taskId").unwrap();
    let value = v8::String::new(scope, &task.task_id).unwrap();
    event.set(scope, key.into(), value.into());

    let key = v8::String::new(scope, "attempt").unwrap();
    let value = v8::Number::new(scope, task.attempt as f64);
    event.set(scope, key.into(), value.into());

    if let Some(payload) = &task.payload {
        let key = v8::String::new(scope, "payload").unwrap();
        let json = serde_json::to_string(payload).expect("a JSON value serialises");
        let json = v8::String::new(scope, &json).unwrap();

        if let Some(parsed) = v8::json::parse(scope, json) {
            event.set(scope, key.into(), parsed);
        }
    }

    if let Some(TaskSource::Schedule { time, cron }) = &task.source {
        let key = v8::String::new(scope, "scheduledTime").unwrap();
        let value = v8::Number::new(scope, *time as f64);
        event.set(scope, key.into(), value.into());

        if let Some(cron) = cron {
            let key = v8::String::new(scope, "cron").unwrap();
            let value = v8::String::new(scope, cron).unwrap();
            event.set(scope, key.into(), value.into());
        }
    }
}

/// Hands a request to the guest as a `Request` built from these parts, and
/// answers the handle for it. A streamed body arrives as `body_stream_id`, a
/// buffered one is taken out of `body`.
#[allow(clippy::too_many_arguments)]
pub fn trigger_fetch_handler(
    scope: &mut v8::ContextScope<v8::HandleScope>,
    dispatcher: &v8::Global<v8::Object>,
    url: &str,
    method: &str,
    headers: &HashMap<String, String>,
    body: &mut RequestBody,
    body_stream_id: Option<u64>,
) -> Result<v8::Global<v8::Object>, String> {
    let global = scope.get_current_context().global(scope);

    // Get Request constructor
    let request_key = v8::String::new(scope, "Request").unwrap();
    let request_constructor = global
        .get(scope, request_key.into())
        .and_then(|v| v8::Local::<v8::Function>::try_from(v).ok());

    let request_obj = if let Some(request_ctor) = request_constructor {
        // Create init object with method, headers, body
        let init_obj = v8::Object::new(scope);

        let method_key = v8::String::new(scope, "method").unwrap();
        let method_val = v8::String::new(scope, method).unwrap();
        init_obj.set(scope, method_key.into(), method_val.into());

        // A client may put a body on a GET; the standard's refusal is for guest
        // code, not for what arrived on the wire.
        let from_host_key = v8::String::new(scope, "_fromHost").unwrap();
        let from_host_val = v8::Boolean::new(scope, true);
        init_obj.set(scope, from_host_key.into(), from_host_val.into());

        // Create headers object for init
        let headers_obj = v8::Object::new(scope);

        for (key, value) in headers {
            let k = v8::String::new(scope, key).unwrap();
            let v = v8::String::new(scope, value).unwrap();
            headers_obj.set(scope, k.into(), v.into());
        }

        let headers_key = v8::String::new(scope, "headers").unwrap();
        init_obj.set(scope, headers_key.into(), headers_obj.into());

        // Add body - either as stream ID or buffered Uint8Array
        if let Some(stream_id) = body_stream_id {
            // Streaming body - pass stream ID so JS can create ReadableStream
            let stream_id_key = v8::String::new(scope, "_bodyStreamId").unwrap();
            let stream_id_val = v8::Number::new(scope, stream_id as f64);
            init_obj.set(scope, stream_id_key.into(), stream_id_val.into());
        } else if let RequestBody::Bytes(body_bytes) = std::mem::take(body)
            && !body_bytes.is_empty()
        {
            // Buffered body - pass as Uint8Array for binary support
            let len = body_bytes.len();
            let vec: Vec<u8> = body_bytes.into(); // zero-copy if uniquely owned
            let Some(array_buffer) = crate::v8_helpers::array_buffer_or_range_error(scope, vec)
            else {
                return Err(
                    "the request's body would pass the request's buffer bound".to_string()
                );
            };
            let uint8_array = v8::Uint8Array::new(scope, array_buffer, 0, len).unwrap();

            let body_key = v8::String::new(scope, "body").unwrap();
            init_obj.set(scope, body_key.into(), uint8_array.into());
        }

        // Call new Request(url, init)
        let url_val = v8::String::new(scope, url).unwrap();
        request_ctor
            .new_instance(scope, &[url_val.into(), init_obj.into()])
            .unwrap_or_else(|| v8::Object::new(scope))
    } else {
        // Fallback to plain object if Request not available
        let obj = v8::Object::new(scope);
        let url_key = v8::String::new(scope, "url").unwrap();
        let url_val = v8::String::new(scope, url).unwrap();
        obj.set(scope, url_key.into(), url_val.into());

        let method_key = v8::String::new(scope, "method").unwrap();
        let method_val = v8::String::new(scope, method).unwrap();
        obj.set(scope, method_key.into(), method_val.into());

        let headers_obj = v8::Object::new(scope);

        for (key, value) in headers {
            let k = v8::String::new(scope, key).unwrap();
            let v = v8::String::new(scope, value).unwrap();
            headers_obj.set(scope, k.into(), v.into());
        }

        let headers_key = v8::String::new(scope, "headers").unwrap();
        obj.set(scope, headers_key.into(), headers_obj.into());
        obj
    };

    dispatch(scope, dispatcher, "fetch", request_obj.into())
}

/// The Response the handle answered, as an HttpResponse: its body streams
/// when the guest streams it, and is buffered otherwise.
///
/// `head_request` says the request was a `HEAD`: like a `204` or `304`
/// answer, it has no body on the wire, so a stream given back is not asked
/// for and is closed instead of taken (vendor/VENDORED.md, patch 10).
///
/// The answer is the code's: reading it may throw, and every read is fallible
/// and bounded (blackbox/CONTRACT.md, "The answer is read with a bound too").
/// The reads run under one `TryCatch`, so a throw ends the answer with the
/// reason and no read is made while an exception is pending.
pub fn read_response_object(
    scope: &mut v8::ContextScope<v8::HandleScope>,
    handle: Option<v8::Local<v8::Object>>,
    stream_manager: &Arc<StreamManager>,
    buffer_size: usize,
    head_request: bool,
) -> Result<(u16, HttpResponse), String> {
    use std::pin::pin;

    let tc = pin!(v8::TryCatch::new(scope));
    let mut tc = tc.init();

    let answer = read_answer(&mut tc, handle, stream_manager, buffer_size, head_request);

    if tc.has_terminated() {
        tc.rethrow();
        return Err("the answer could not be read: the request was ended".to_string());
    }

    if tc.exception().is_some() {
        // Read to its bound (vendor/VENDORED.md, patch 63)
        let text = tc
            .message()
            .map(|message| {
                let text = message.get(&tc);
                crate::execution_context::error_text(&tc, text)
            })
            .unwrap_or_else(|| "unknown exception".to_string());

        return Err(format!("the answer could not be read: {text}"));
    }

    answer
}

/// The answer's fields, one read each, bounded: `read_response_object` catches
/// what any of them throws.
fn read_answer(
    scope: &mut v8::PinScope,
    handle: Option<v8::Local<v8::Object>>,
    stream_manager: &Arc<StreamManager>,
    buffer_size: usize,
    head_request: bool,
) -> Result<(u16, HttpResponse), String> {
    let Some(handle) = handle else {
        return Err("No response set".to_string());
    };

    let answer_key = v8::String::new(scope, "answer").unwrap();
    let Some(answer) = handle.get(scope, answer_key.into()) else {
        return Err("the answer could not be read".to_string());
    };
    let Ok(promise) = v8::Local::<v8::Promise>::try_from(answer) else {
        return Err("No response set".to_string());
    };

    if promise.state() != v8::PromiseState::Fulfilled {
        return Err("No response set".to_string());
    }

    let Some(resp_obj) = promise.result(scope).to_object(scope) else {
        return Err("the answer could not be read".to_string());
    };

    let status_key = v8::String::new(scope, "status").unwrap();
    let Some(status_value) = resp_obj.get(scope, status_key.into()) else {
        return Err("the answer's status could not be read".to_string());
    };
    let status = if status_value.is_null_or_undefined() {
        200
    } else if status_value.is_number() {
        let number = status_value.number_value(scope).unwrap_or(f64::NAN);
        if !number.is_finite() || number.fract() != 0.0 || !(100.0..=599.0).contains(&number) {
            return Err(format!("the answer's status is not a status: {number}"));
        }
        number as u16
    } else {
        return Err("the answer's status is not a number".to_string());
    };

    // Check if response has _responseStreamId (streaming body), and say it now,
    // before the answer is handed to the host, so that the host can send a body
    // it feeds itself and knows whether the guest read it (vendor/VENDORED.md,
    // patch 6).
    let response_stream_id_key = v8::String::new(scope, "_responseStreamId").unwrap();
    let Some(id_value) = resp_obj.get(scope, response_stream_id_key.into()) else {
        return Err("the answer's stream id could not be read".to_string());
    };
    let response_stream_id = if id_value.is_null() || id_value.is_undefined() {
        None
    } else if id_value.is_uint32() {
        id_value.uint32_value(scope).map(u64::from)
    } else {
        return Err("the answer's stream id is not a stream id".to_string());
    };

    // Extract headers (handles both Headers instance and plain object), with
    // the answer's bound.
    let headers = match extract_headers(scope, resp_obj) {
        Ok(headers) => headers,
        Err(AnswerHeaders::Past(text)) => {
            // Patch 56: the host learns that the answer passed the bound from
            // this mark, not from the text.
            stream_manager.note_answer_headers_past();
            return Err(text);
        }
        Err(AnswerHeaders::Unreadable(text)) => return Err(text),
    };

    // Determine body type: streaming or buffered
    let body = if let Some(stream_id) = response_stream_id {
        // An answer with no body on the wire has none: nothing of a stream
        // given back is asked for, and it is closed (patch 10).
        if head_request || matches!(status, 204 | 304) {
            stream_manager.close_stream(stream_id);
            ResponseBody::None
        } else if let Some(receiver) = stream_manager.take_receiver(stream_id) {
            let (tx, rx) = tokio::sync::mpsc::channel(buffer_size);

            // Clone stream_manager to use in the spawned task
            let stream_manager = stream_manager.clone();

            // Spawn task to convert StreamChunk -> Result<Bytes, String>
            // IMPORTANT: Use tokio::spawn (not spawn_local) so this task survives
            // when the LocalSet is dropped (production pattern with thread-pinned pool)
            tokio::spawn(async move {
                let mut receiver = receiver;

                loop {
                    tokio::select! {
                        chunk = receiver.recv() => {
                            match chunk {
                                Some(StreamChunk::Data(bytes)) => {
                                    if tx.send(Ok(bytes)).await.is_err() {
                                        stream_manager.close_stream(stream_id);
                                        break;
                                    }
                                }
                                Some(StreamChunk::Done) => {
                                    break;
                                }
                                Some(StreamChunk::Error(e)) => {
                                    let _ = tx.send(Err(e)).await;
                                    break;
                                }
                                None => {
                                    // The source ended without its end (the
                                    // stream was closed, or the request ended
                                    // mid-body). Never a clean end for a body
                                    // the host sends: with a chunked answer a
                                    // clean terminator would claim whole what
                                    // is short (vendor/VENDORED.md, patch
                                    // 13).
                                    let _ = tx
                                        .send(Err(
                                            "the body's source ended without its end".to_string(),
                                        ))
                                        .await;
                                    break;
                                }
                            }
                        }

                        _ = tx.closed() => {
                            stream_manager.close_stream(stream_id);
                            break;
                        }
                    }
                }
            });

            ResponseBody::Stream(rx)
        } else {
            ResponseBody::None
        }
    } else {
        // Buffered body - use _getRawBody(), whose answer is the code's: it may
        // throw, and a buffer larger than the request's copy bound is refused
        // before it is copied.
        let get_raw_body_key = v8::String::new(scope, "_getRawBody").unwrap();
        let Some(get_raw_body_val) = resp_obj.get(scope, get_raw_body_key.into()) else {
            return Err("the answer's body could not be read".to_string());
        };

        let body_bytes = if get_raw_body_val.is_null_or_undefined() {
            bytes::Bytes::new()
        } else if let Ok(get_raw_body_fn) = v8::Local::<v8::Function>::try_from(get_raw_body_val) {
            let Some(result_val) = get_raw_body_fn.call(scope, resp_obj.into(), &[]) else {
                return Err("the answer's body could not be read".to_string());
            };
            if let Ok(uint8_array) = v8::Local::<v8::Uint8Array>::try_from(result_val) {
                let len = uint8_array.byte_length();
                // Patched (vendor/VENDORED.md, patch 59): a body past the
                // request's `response-size` is refused before it is copied,
                // and the mark says why.
                if len > stream_manager.answer_body_bound() {
                    stream_manager.note_answer_body_past();
                    return Err(format!(
                        "the answer's body is {len} bytes, past the request's response size"
                    ));
                }
                let bound = crate::v8_helpers::copy_bound(scope);
                if len > bound {
                    return Err(format!(
                        "the answer's body is {len} bytes, past the request's buffer bound of {bound} bytes"
                    ));
                }
                let mut bytes_vec = vec![0u8; len];
                uint8_array.copy_contents(&mut bytes_vec);
                bytes::Bytes::from(bytes_vec)
            } else {
                bytes::Bytes::new()
            }
        } else {
            return Err("the answer's body is not a buffer".to_string());
        };

        ResponseBody::Bytes(body_bytes)
    };

    // Said last, once the whole answer has been read: an answer refused after
    // its stream id is not noted as a host-fed body (vendor/VENDORED.md,
    // patch 27).
    if let Some(stream_id) = response_stream_id {
        stream_manager.note_host_response(stream_id);
    }

    let response = HttpResponse {
        status,
        headers,
        body,
    };

    Ok((status, response))
}
