#[cfg(feature = "invoke")]
use super::super::scheduler::{InvokeFuture, PANICKED};
use super::super::scheduler::FetchFuture;
#[cfg(feature = "invoke")]
use super::super::call_args;
use super::super::{CallbackId, SchedulerMessage};
use super::state::FetchState;
use crate::v8_helpers::{throw_argument, throw_type_error};
use openworkers_core::{
    D1Op, DatabaseOp, HttpMethod, HttpRequest, KvOp, OperationsHandle, RequestBody, SqlParam,
    StorageOp,
};
#[cfg(feature = "invoke")]
use openworkers_core::{InvokeResult, Operation, OperationResult};
use serde::Deserialize;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use tokio::sync::mpsc;
use v8;

/// Request options from JavaScript fetch()
#[derive(Deserialize)]
struct FetchOptions {
    url: String,
    #[serde(default = "default_method")]
    method: String,
    #[serde(default)]
    headers: HashMap<String, String>,
    #[serde(default)]
    body: Option<serde_v8::JsBuffer>,
}

fn default_method() -> String {
    "GET".to_string()
}

/// Storage operation parameters
#[derive(Deserialize)]
struct StorageParams {
    #[serde(default)]
    key: String,
    #[serde(default)]
    body: Option<serde_v8::JsBuffer>,
    #[serde(default)]
    prefix: Option<String>,
    #[serde(default)]
    limit: Option<u32>,
}

/// KV operation parameters
#[derive(Deserialize)]
struct KvParams {
    #[serde(default)]
    key: String,
    #[serde(default)]
    value: Option<serde_json::Value>,
    #[serde(default, rename = "expiresIn")]
    expires_in: Option<u64>,
    #[serde(default)]
    prefix: Option<String>,
    #[serde(default)]
    limit: Option<u32>,
}

/// Database query parameters
#[derive(Deserialize)]
struct DatabaseParams {
    sql: String,
    #[serde(default)]
    params: Vec<SqlParam>,
}

/// Why a request's options were not read: the guest's own code threw while
/// they were read (its exception is pending and is the answer), or the options
/// are not a request and `message` says why.
enum NotARequest {
    Threw,
    Message(String),
}

/// The request a JS options object describes, or why it describes none.
fn parse_http_request(
    scope: &mut v8::PinScope,
    options: v8::Local<v8::Value>,
) -> Result<HttpRequest, NotARequest> {
    let opts: FetchOptions = match serde_v8::from_v8_any(scope, options) {
        Ok(opts) => opts,
        Err(serde_v8::Error::PendingException) => return Err(NotARequest::Threw),
        Err(e) => {
            return Err(NotARequest::Message(format!(
                "fetch: the options are not a request object: {e}"
            )));
        }
    };
    let method: HttpMethod = opts
        .method
        .parse()
        .map_err(|()| NotARequest::Message(format!("fetch: unknown method \"{}\"", opts.method)))?;
    let body = match opts.body {
        Some(buf) => RequestBody::Bytes(bytes::Bytes::from(buf.to_vec())),
        None => RequestBody::None,
    };

    Ok(HttpRequest {
        url: opts.url,
        method,
        headers: opts.headers,
        body,
    })
}

/// Throws why a request's options were not read, unless the guest's own
/// exception is pending: that one is the answer, and is not replaced.
fn throw_not_a_request(scope: &mut v8::PinScope, why: NotARequest) {
    match why {
        NotARequest::Threw => {}
        NotARequest::Message(message) => throw_type_error(scope, &message),
    }
}

/// The resolve and reject callbacks an async op takes, or a TypeError thrown
/// in their place: an op that returns without them leaves the promise pending.
pub(super) fn resolve_reject<'a>(
    scope: &mut v8::PinScope,
    resolve: v8::Local<'a, v8::Value>,
    reject: v8::Local<'a, v8::Value>,
) -> Option<(v8::Local<'a, v8::Function>, v8::Local<'a, v8::Function>)> {
    let resolve = v8::Local::<v8::Function>::try_from(resolve);
    let reject = v8::Local::<v8::Function>::try_from(reject);

    match (resolve, reject) {
        (Ok(resolve), Ok(reject)) => Some((resolve, reject)),
        _ => {
            throw_type_error(scope, "the resolve and reject callbacks are not functions");
            None
        }
    }
}

/// Register success callback and return callback ID
fn register_callback(
    state: &FetchState,
    scope: &mut v8::PinScope,
    success_fn: v8::Local<v8::Function>,
) -> CallbackId {
    let callback_id = {
        let mut id = state.next_id.borrow_mut();
        let current = *id;
        *id += 1;
        current
    };

    state
        .callbacks
        .borrow_mut()
        .insert(callback_id, v8::Global::new(scope, success_fn));

    callback_id
}

/// Register success and error callbacks and return callback ID
pub(super) fn register_callbacks_with_error(
    state: &FetchState,
    scope: &mut v8::PinScope,
    success_fn: v8::Local<v8::Function>,
    error_fn: v8::Local<v8::Function>,
) -> CallbackId {
    let callback_id = register_callback(state, scope, success_fn);

    state
        .error_callbacks
        .borrow_mut()
        .insert(callback_id, v8::Global::new(scope, error_fn));

    callback_id
}

/// Set up a native binding function for HTTP-based bindings (fetch, worker)
///
/// Both __nativeBindingFetch and __nativeBindingWorker have identical logic,
/// differing only in the SchedulerMessage variant they send.
fn setup_binding_fetch_helper<F>(scope: &mut v8::PinScope, key: &str, message_fn: F)
where
    F: Fn(CallbackId, String, HttpRequest) -> SchedulerMessage + Copy + 'static,
{
    let func = v8::Function::new(
        scope,
        move |scope: &mut v8::PinScope,
              args: v8::FunctionCallbackArguments,
              mut _retval: v8::ReturnValue| {
            let Some(state) = get_state!(scope, FetchState) else {
                return;
            };

            let binding_name = match serde_v8::from_v8_any::<String>(scope, args.get(0)) {
                Ok(value) => value,
                Err(error) => {
                    return throw_argument(scope, &error, "binding fetch: the binding name is not a string");
                }
            };

            let request = match parse_http_request(scope, args.get(1)) {
                Ok(request) => request,
                Err(why) => return throw_not_a_request(scope, why),
            };

            let Some((success_fn, error_fn)) = resolve_reject(scope, args.get(2), args.get(3))
            else {
                return;
            };

            let callback_id = register_callbacks_with_error(&state, scope, success_fn, error_fn);

            let _ = state
                .scheduler_tx
                .send(message_fn(callback_id, binding_name, request));
        },
    )
    .unwrap();

    let global = scope.get_current_context().global(scope);
    let key_v8 = v8::String::new(scope, key).unwrap();
    global.set(scope, key_v8.into(), func.into());
}

pub fn setup_fetch(
    scope: &mut v8::PinScope,
    scheduler_tx: mpsc::UnboundedSender<SchedulerMessage>,
    callbacks: Rc<RefCell<HashMap<CallbackId, v8::Global<v8::Function>>>>,
    error_callbacks: Rc<RefCell<HashMap<CallbackId, v8::Global<v8::Function>>>>,
    next_id: Rc<RefCell<CallbackId>>,
    ops: OperationsHandle,
    #[cfg(feature = "invoke")] inline_calls: Rc<std::cell::Cell<u32>>,
    natives: super::Natives,
) {
    let state = FetchState {
        scheduler_tx,
        callbacks,
        error_callbacks,
        next_id,
        frames: std::sync::Arc::default(),
        ops,
        #[cfg(feature = "invoke")]
        inline_calls,
    };

    store_state!(scope, state);

    // The natives of the kinds this embedder does not serve are never put into
    // the context (see `super::Natives`): not registered and then deleted,
    // which code could race or undo, but absent from the start.
    if !natives.all() {
        setup_served_js_helpers(scope);

        #[cfg(feature = "invoke")]
        setup_invoke(scope);

        return;
    }

    // Create __nativeFetchStreaming for streaming fetch
    let native_fetch_streaming_fn = v8::Function::new(
        scope,
        |scope: &mut v8::PinScope,
         args: v8::FunctionCallbackArguments,
         mut _retval: v8::ReturnValue| {
            let Some(state) = get_state!(scope, FetchState) else {
                return;
            };

            let request = match parse_http_request(scope, args.get(0)) {
                Ok(request) => request,
                Err(why) => return throw_not_a_request(scope, why),
            };

            let Some((resolve, reject)) = resolve_reject(scope, args.get(1), args.get(2)) else {
                return;
            };

            let callback_id = register_callbacks_with_error(&state, scope, resolve, reject);

            // Enter the host now, inside the guest's call, so it sees the
            // request in flight (see setup_invoke); the scheduler drives the rest
            let ops = state.ops.clone();
            let mut call: FetchFuture =
                Box::pin(async move { ops.handle(openworkers_core::Operation::Fetch(request)).await });
            let mut context = std::task::Context::from_waker(std::task::Waker::noop());
            let call: FetchFuture = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                call.as_mut().poll(&mut context)
            })) {
                Ok(std::task::Poll::Ready(result)) => Box::pin(async move { result }),
                Ok(std::task::Poll::Pending) => call,
                Err(_) => Box::pin(async {
                    openworkers_core::OperationResult::Http(Err("fetch: the host panicked".into()))
                }),
            };

            let _ = state
                .scheduler_tx
                .send(SchedulerMessage::FetchStreaming(callback_id, call));
        },
    )
    .unwrap();

    register_fn!(scope, "__nativeFetchStreaming", native_fetch_streaming_fn);

    // Create __nativeBindingFetch for binding-based fetch (assets, storage)
    setup_binding_fetch_helper(scope, "__nativeBindingFetch", |id, name, req| {
        SchedulerMessage::BindingFetch(id, name, req)
    });

    // Create __nativeBindingStorage for storage operations (get/put/head/list/delete)
    let native_binding_storage_fn = v8::Function::new(
        scope,
        |scope: &mut v8::PinScope,
         args: v8::FunctionCallbackArguments,
         mut _retval: v8::ReturnValue| {
            let Some(state) = get_state!(scope, FetchState) else {
                return;
            };

            let binding_name = match serde_v8::from_v8_any::<String>(scope, args.get(0)) {
                Ok(value) => value,
                Err(error) => {
                    return throw_argument(scope, &error, "storage: the binding name is not a string");
                }
            };

            let operation = match serde_v8::from_v8_any::<String>(scope, args.get(1)) {
                Ok(value) => value,
                Err(error) => {
                    return throw_argument(scope, &error, "storage: the operation is not a string");
                }
            };

            let params = match serde_v8::from_v8_any::<StorageParams>(scope, args.get(2)) {
                Ok(value) => value,
                Err(error) => {
                    return throw_argument(scope, &error, &format!("storage: bad parameters: {error}"));
                }
            };

            let storage_op = match operation.as_str() {
                "get" => StorageOp::Get { key: params.key },
                "fetch" => StorageOp::Fetch { key: params.key },
                "put" => match params.body {
                    Some(body) => StorageOp::Put {
                        key: params.key,
                        body: body.to_vec(),
                    },
                    None => return throw_type_error(scope, "storage put: takes a body"),
                },
                "head" => StorageOp::Head { key: params.key },
                "list" => StorageOp::List {
                    prefix: params.prefix,
                    limit: params.limit,
                },
                "delete" => StorageOp::Delete { key: params.key },
                _ => {
                    let message = format!("storage: unknown operation \"{operation}\"");
                    return throw_type_error(scope, &message);
                }
            };

            let Some((resolve_fn, reject_fn)) = resolve_reject(scope, args.get(3), args.get(4))
            else {
                return;
            };

            let callback_id = register_callbacks_with_error(&state, scope, resolve_fn, reject_fn);

            let _ = state.scheduler_tx.send(SchedulerMessage::BindingStorage(
                callback_id,
                binding_name,
                storage_op,
            ));
        },
    )
    .unwrap();

    register_fn!(scope, "__nativeBindingStorage", native_binding_storage_fn);

    // Create __nativeBindingKv for KV operations (get/put/delete)
    let native_binding_kv_fn = v8::Function::new(
        scope,
        |scope: &mut v8::PinScope,
         args: v8::FunctionCallbackArguments,
         mut _retval: v8::ReturnValue| {
            let Some(state) = get_state!(scope, FetchState) else {
                return;
            };

            let binding_name = match serde_v8::from_v8_any::<String>(scope, args.get(0)) {
                Ok(value) => value,
                Err(error) => {
                    return throw_argument(scope, &error, "kv: the binding name is not a string");
                }
            };

            let operation = match serde_v8::from_v8_any::<String>(scope, args.get(1)) {
                Ok(value) => value,
                Err(error) => {
                    return throw_argument(scope, &error, "kv: the operation is not a string");
                }
            };

            let params = match serde_v8::from_v8_any::<KvParams>(scope, args.get(2)) {
                Ok(value) => value,
                Err(error) => {
                    return throw_argument(scope, &error, &format!("kv: bad parameters: {error}"));
                }
            };

            let kv_op = match operation.as_str() {
                "get" => KvOp::Get { key: params.key },
                "put" => match params.value {
                    Some(value) => KvOp::Put {
                        key: params.key,
                        value,
                        expires_in: params.expires_in,
                    },
                    None => return throw_type_error(scope, "kv put: takes a value"),
                },
                "delete" => KvOp::Delete { key: params.key },
                "list" => KvOp::List {
                    prefix: params.prefix,
                    limit: params.limit,
                },
                _ => {
                    let message = format!("kv: unknown operation \"{operation}\"");
                    return throw_type_error(scope, &message);
                }
            };

            let Some((resolve_fn, reject_fn)) = resolve_reject(scope, args.get(3), args.get(4))
            else {
                return;
            };

            let callback_id = register_callbacks_with_error(&state, scope, resolve_fn, reject_fn);

            let _ = state.scheduler_tx.send(SchedulerMessage::BindingKv(
                callback_id,
                binding_name,
                kv_op,
            ));
        },
    )
    .unwrap();

    register_fn!(scope, "__nativeBindingKv", native_binding_kv_fn);

    // Create __nativeBindingDatabase for database operations (query)
    // Args: (binding_name, operation, params, resolve, reject)
    let native_binding_database_fn = v8::Function::new(
        scope,
        |scope: &mut v8::PinScope,
         args: v8::FunctionCallbackArguments,
         mut _retval: v8::ReturnValue| {
            let Some(state) = get_state!(scope, FetchState) else {
                return;
            };

            let binding_name = match serde_v8::from_v8_any::<String>(scope, args.get(0)) {
                Ok(value) => value,
                Err(error) => {
                    return throw_argument(scope, &error, "database: the binding name is not a string");
                }
            };

            let operation = match serde_v8::from_v8_any::<String>(scope, args.get(1)) {
                Ok(value) => value,
                Err(error) => {
                    return throw_argument(scope, &error, "database: the operation is not a string");
                }
            };

            let params = match serde_v8::from_v8_any::<DatabaseParams>(scope, args.get(2)) {
                Ok(params) => params,
                Err(e) => {
                    return throw_type_error(scope, &format!("database: bad parameters: {e}"));
                }
            };

            let database_op = match operation.as_str() {
                "query" => DatabaseOp::Query {
                    sql: params.sql,
                    params: params.params,
                },
                _ => {
                    let message = format!("database: unknown operation \"{operation}\"");
                    return throw_type_error(scope, &message);
                }
            };

            let Some((resolve_fn, reject_fn)) = resolve_reject(scope, args.get(3), args.get(4))
            else {
                return;
            };

            let callback_id = register_callbacks_with_error(&state, scope, resolve_fn, reject_fn);

            let _ = state.scheduler_tx.send(SchedulerMessage::BindingDatabase(
                callback_id,
                binding_name,
                database_op,
            ));
        },
    )
    .unwrap();

    register_fn!(scope, "__nativeBindingDatabase", native_binding_database_fn);

    // Create __nativeBindingD1 for D1 operations; js/env.js builds the op
    // Args: (binding_name, op, resolve, reject)
    let native_binding_d1_fn = v8::Function::new(
        scope,
        |scope: &mut v8::PinScope,
         args: v8::FunctionCallbackArguments,
         mut _retval: v8::ReturnValue| {
            let Some(state) = get_state!(scope, FetchState) else {
                return;
            };

            let binding_name = match serde_v8::from_v8_any::<String>(scope, args.get(0)) {
                Ok(value) => value,
                Err(error) => {
                    return throw_argument(scope, &error, "d1: the binding name is not a string");
                }
            };

            let d1_op = match serde_v8::from_v8_any::<D1Op>(scope, args.get(1)) {
                Ok(op) => op,
                Err(error) => {
                    return throw_argument(scope, &error, &format!("D1_TYPE_ERROR: {error}"));
                }
            };

            let Some((resolve_fn, reject_fn)) = resolve_reject(scope, args.get(2), args.get(3))
            else {
                return;
            };

            let callback_id = register_callbacks_with_error(&state, scope, resolve_fn, reject_fn);

            let _ = state.scheduler_tx.send(SchedulerMessage::BindingD1(
                callback_id,
                binding_name,
                d1_op,
            ));
        },
    )
    .unwrap();

    register_fn!(scope, "__nativeBindingD1", native_binding_d1_fn);

    #[cfg(feature = "invoke")]
    setup_invoke(scope);

    // Create __nativeBindingWorker for worker-to-worker calls
    setup_binding_fetch_helper(scope, "__nativeBindingWorker", |id, name, req| {
        SchedulerMessage::BindingWorker(id, name, req)
    });

    // __nativeBindingDurableObject(name, id, request, resolve, reject)
    let native_binding_durable_object_fn = v8::Function::new(
        scope,
        |scope: &mut v8::PinScope,
         args: v8::FunctionCallbackArguments,
         mut _retval: v8::ReturnValue| {
            let Some(state) = get_state!(scope, FetchState) else {
                return;
            };

            let binding = match serde_v8::from_v8_any::<String>(scope, args.get(0)) {
                Ok(value) => value,
                Err(error) => {
                    return throw_argument(scope, &error, "durable object: the binding name is not a string");
                }
            };

            let id = match serde_v8::from_v8_any::<String>(scope, args.get(1)) {
                Ok(value) => value,
                Err(error) => {
                    return throw_argument(scope, &error, "durable object: the id is not a string");
                }
            };

            let request = match parse_http_request(scope, args.get(2)) {
                Ok(request) => request,
                Err(why) => return throw_not_a_request(scope, why),
            };

            let Some((resolve, reject)) = resolve_reject(scope, args.get(3), args.get(4)) else {
                return;
            };

            let callback_id = register_callbacks_with_error(&state, scope, resolve, reject);

            let _ = state
                .scheduler_tx
                .send(SchedulerMessage::BindingDurableObject(
                    callback_id,
                    binding,
                    id,
                    request,
                ));
        },
    )
    .unwrap();

    register_fn!(
        scope,
        "__nativeBindingDurableObject",
        native_binding_durable_object_fn
    );

    // The runtime's own `fetch`, which an embedder serving its own replaces
    // (the platform serves `fetch` through the `invoke` binding); the helpers
    // it builds on were installed by `setup_served_js_helpers`.
    let code = r#"
        globalThis.fetch = async function(input, options) {
            // Normalize input (handles Request, URL, string)
            const normalized = __normalizeFetchInput(input, options);
            let { url, method, headers, body } = normalized;

            if (body instanceof ReadableStream) {
                console.warn('[fetch] ReadableStream body detected - buffering entire stream before sending');
            }

            body = await __encodeFetchBody(body, headers);

            // Check for WebSocket upgrade
            const upgradeKey = Object.keys(headers).find(
                function(k) { return k.toLowerCase() === 'upgrade'; }
            );

            if (upgradeKey && headers[upgradeKey].toLowerCase() === 'websocket') {
                return new Promise(function(resolve, reject) {
                    __nativeWebSocketConnect(url, headers, function(wsId) {
                        const ws = WebSocket.__adopt(wsId);
                        resolve(new Response(null, { status: 101, webSocket: ws }));
                    }, reject);
                });
            }

            return new Promise((resolve, reject) => {
                const fetchOptions = { url, method, headers, body };

                // Use streaming fetch
                __nativeFetchStreaming(fetchOptions, (meta) => {
                    // meta = {status, statusText, headers, streamId}
                    resolve(__responseFromMeta(meta));
                }, reject);
            });
        };
    "#;

    setup_served_js_helpers(scope);
    exec_js!(scope, code);
}

/// Calls settled inline, panics included, in one round of the event loop or
/// one turn of a Durable Object. Past this, the calls go through the
/// scheduler. One poll runs up to MAX_COALESCE_ROUNDS (4) rounds, so it may
/// settle up to 4 x 16 calls inline before it gives the thread back.
#[cfg(feature = "invoke")]
const MAX_INLINE_CALLS: u32 = 16;

/// The most calls of the host a request has made and not been answered
/// (vendor/VENDORED.md, patch 60; chosen by the agent): above the 1,024 the
/// host holds under way (`calls`) and the 10,000 a request makes in all by
/// default (`request-operations`), so that it is met only by code that
/// makes more than 16,384 calls in one turn without awaiting one, which are
/// past those bounds already.
#[cfg(feature = "invoke")]
const MAX_UNANSWERED_CALLS: usize = 16_384;

/// The JS helpers a `fetch` body goes through, whose bytes the native ops take
/// as they are. An embedder that serves `fetch` itself installs them all the
/// same: the platform's own `fetch` (`__vm_fetch`) calls
/// `__encodeFetchBody` (crates/vibe/src/runner/prelude.js).
fn setup_served_js_helpers(scope: &mut v8::PinScope) {
    let code = r#"
        // Serialize FormData to multipart/form-data
        async function __serializeFormData(formData) {
            const boundary = '----OpenWorkersBoundary' + Math.random().toString(36).slice(2);
            const CRLF = '\r\n';
            const parts = [];

            for (const [name, value, filename] of formData._entries) {
                let part = '--' + boundary + CRLF;

                if (value instanceof Blob) {
                    const fname = filename || (value.name ? value.name : 'blob');
                    part += 'Content-Disposition: form-data; name="' + name + '"; filename="' + fname + '"' + CRLF;
                    part += 'Content-Type: ' + (value.type || 'application/octet-stream') + CRLF + CRLF;

                    const headerBytes = new TextEncoder().encode(part);
                    const blobBytes = value._getBytes();
                    const crlfBytes = new TextEncoder().encode(CRLF);

                    parts.push(headerBytes);
                    parts.push(blobBytes);
                    parts.push(crlfBytes);
                } else {
                    part += 'Content-Disposition: form-data; name="' + name + '"' + CRLF + CRLF;
                    part += String(value) + CRLF;
                    parts.push(new TextEncoder().encode(part));
                }
            }

            parts.push(new TextEncoder().encode('--' + boundary + '--' + CRLF));

            // Concatenate all parts
            const totalLength = parts.reduce((sum, p) => sum + p.length, 0);
            const result = new Uint8Array(totalLength);
            let offset = 0;

            for (const part of parts) {
                result.set(part, offset);
                offset += part.length;
            }

            return { body: result, boundary: boundary };
        }

        // The bytes a fetch body carries, as the native ops take them. Sets the
        // content type a FormData or URLSearchParams body implies when the
        // caller set none.
        globalThis.__encodeFetchBody = async function(body, headers) {
            let contentType = null;

            if (body instanceof ReadableStream) {
                body = await __bufferBody(body);
            }

            if (body instanceof FormData) {
                const serialized = await __serializeFormData(body);
                body = serialized.body;
                contentType = 'multipart/form-data; boundary=' + serialized.boundary;
            }

            if (body instanceof URLSearchParams) {
                body = new TextEncoder().encode(body.toString());
                contentType = 'application/x-www-form-urlencoded;charset=UTF-8';
            }

            if (body instanceof Blob) {
                body = new Uint8Array(await body.arrayBuffer());
            }

            if (body instanceof ArrayBuffer) {
                body = new Uint8Array(body);
            }

            if (body !== null && body !== undefined && typeof body !== 'object') {
                body = new TextEncoder().encode(String(body));
            }

            if (contentType && !headers['Content-Type'] && !headers['content-type']) {
                headers['Content-Type'] = contentType;
            }

            return body ?? null;
        };
    "#;

    exec_js!(scope, code);
}

/// Calls a host function inline, and settles its promise at once when it is ready.
///
/// No re-entry: the inline poll runs Rust code of the host only. It must not run
/// JavaScript and must not enter the isolate.
#[cfg(feature = "invoke")]
fn setup_invoke(scope: &mut v8::PinScope) {
    let native_binding_invoke_fn = v8::Function::new(
        scope,
        |scope: &mut v8::PinScope,
         args: v8::FunctionCallbackArguments,
         mut _retval: v8::ReturnValue| {
            let Some(state) = get_state!(scope, FetchState) else {
                return;
            };

            // Patched (vendor/VENDORED.md, patch 63): the binding's name and
            // the command are names, read to their 1 KiB as the other names
            // are (patch 35), before the arguments are looked at: a longer
            // one, or one that is not a string, throws a `TypeError` and
            // nothing more of it is copied.
            let Some(binding) = crate::v8_helpers::name_arg(scope, &args, 0) else {
                return;
            };

            let Some(command) = crate::v8_helpers::name_arg(scope, &args, 1) else {
                return;
            };

            // Patched (vendor/VENDORED.md, patch 60): at most
            // `MAX_UNANSWERED_CALLS` calls whose answer the code has not been
            // given; past it the call throws a `RangeError` and nothing of it
            // is kept or sent. Each call not answered holds a callback here
            // and, unless settled inline, one message for the scheduler.
            let full = |scope: &mut v8::PinScope| {
                if state.callbacks.borrow().len() < MAX_UNANSWERED_CALLS {
                    return false;
                }
                crate::v8_helpers::throw_range_error(scope,
                    "a request has at most 16,384 calls of the host not yet answered; this one would be one more");
                true
            };
            if full(scope) {
                return;
            }

            let Some((resolve_fn, reject_fn)) = resolve_reject(scope, args.get(3), args.get(4))
            else {
                return;
            };

            // Patched (vendor/VENDORED.md, patch 5): the arguments are read as
            // JSON.stringify reads them. serde_v8 unwraps a property read
            // that throws (a getter, a Proxy trap), and a panic inside this
            // callback aborts the process; here, what the guest's code
            // throws goes back to the guest.
            //
            // Patched (vendor/VENDORED.md, patch 17): the call's own bound
            // is decided before anything of it is copied. The JSON text's
            // UTF-8 length is asked of the V8 string without copying it, so
            // the request's bound can refuse the call before the copy. A
            // text within it is copied once and scanned for its values;
            // arguments of many small values are refused without being
            // built. The exact size is then reserved before parsing a
            // `serde_json::Value`. What was decided is set for the host
            // (`crate::runtime::call_args`), which is entered inside this
            // call (patch 2) and reads it there.
            let (call_args, decided) = {
                let value = args.get(2);
                if value.is_undefined() {
                    let precheck = get_state!(scope, super::state::StreamState)
                        .and_then(|streams| streams.manager.call_precheck(&binding, 0));
                    if let Some(word) = precheck {
                        (
                            serde_json::Value::Null,
                            call_args::Call::WouldRefuse(word),
                        )
                    } else {
                        let reservation = get_state!(scope, super::state::StreamState)
                            .map(|streams| streams.manager.call_reservation(&binding, 0))
                            .unwrap_or(Ok(None));
                        match reservation {
                            Err(word) => (
                                serde_json::Value::Null,
                                call_args::Call::WouldRefuse(word),
                            ),
                            Ok(reservation) => (
                                serde_json::Value::Null,
                                call_args::Call::Size {
                                    size: 0,
                                    reservation,
                                },
                            ),
                        }
                    }
                } else {
                    let Some(text) = v8::json::stringify(scope, value) else {
                        return;
                    };
                    // A getter or toJSON can enter this native again and
                    // fill the last place. Check before reserving bytes.
                    if full(scope) {
                        return;
                    }
                    let utf8 = text.utf8_length(scope);
                    if utf8 > call_args::TEXT_BYTES {
                        (serde_json::Value::Null, call_args::Call::Refused)
                    } else {
                        let text_size = u64::try_from(utf8).unwrap_or(u64::MAX);
                        let precheck = get_state!(scope, super::state::StreamState)
                            .and_then(|streams| {
                                streams.manager.call_precheck(&binding, text_size)
                            });
                        if let Some(word) = precheck {
                            (
                                serde_json::Value::Null,
                                call_args::Call::WouldRefuse(word),
                            )
                        } else {
                            let text = text.to_rust_string_lossy(scope);
                            let values = call_args::count_values(&text);
                            if values > call_args::VALUES {
                                (serde_json::Value::Null, call_args::Call::Refused)
                            } else {
                                let size = text_size.max(values * call_args::BYTES_A_VALUE);
                                let reservation = get_state!(
                                    scope,
                                    super::state::StreamState
                                )
                                .map(|streams| {
                                    streams.manager.call_reservation(&binding, size)
                                })
                                .unwrap_or(Ok(None));
                                match reservation {
                                    Err(word) => (
                                        serde_json::Value::Null,
                                        call_args::Call::WouldRefuse(word),
                                    ),
                                    Ok(reservation) => {
                                        let parsed = match serde_json::from_str(&text) {
                                            Ok(call_args) => call_args,
                                            // What JSON cannot hold (too deep, say)
                                            // becomes `null`, as before.
                                            Err(_) => serde_json::Value::Null,
                                        };
                                        (
                                            parsed,
                                            call_args::Call::Size { size, reservation },
                                        )
                                    }
                                }
                            }
                        }
                    }
                }
            };

            let callback_id = register_callbacks_with_error(&state, scope, resolve_fn, reject_fn);
            let ops = state.ops.clone();
            let mut call: InvokeFuture = Box::pin(async move {
                let operation = Operation::BindingInvoke {
                    binding,
                    name: command,
                    args: call_args,
                };

                match ops.handle(operation).await {
                    OperationResult::Invoke(result) => result,
                    _ => InvokeResult::Error("Unexpected result type".into()),
                }
            });

            // Always poll once here, inside the guest's call, so the host's
            // handler is entered while the request that made the call is the
            // one in flight (a host reads its per-request state there). Past
            // the budget, the scheduler still settles the call, so the turn ends.
            // What this call decided is set just before, and taken by the
            // host inside the poll; cleared after it, whatever came of it.
            call_args::set(decided);
            let mut context = std::task::Context::from_waker(std::task::Waker::noop());
            let polled = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                call.as_mut().poll(&mut context)
            }));
            if let Some(call_args::Call::Size {
                reservation: Some(token),
                ..
            }) = call_args::clear()
                && let Some(streams) = get_state!(scope, super::state::StreamState)
            {
                streams.manager.cancel_call_reservation(token);
            }

            let result = match polled {
                Ok(std::task::Poll::Ready(result)) if state.inline_calls.get() >= MAX_INLINE_CALLS => {
                    let ready: InvokeFuture = Box::pin(async move { result });
                    let _ = state
                        .scheduler_tx
                        .send(SchedulerMessage::BindingInvoke(callback_id, ready));

                    return;
                }
                Ok(std::task::Poll::Ready(result)) => {
                    state.inline_calls.set(state.inline_calls.get() + 1);

                    result
                }
                Ok(std::task::Poll::Pending) => {
                    let _ = state
                        .scheduler_tx
                        .send(SchedulerMessage::BindingInvoke(callback_id, call));

                    return;
                }
                Err(_) => {
                    drop(call);
                    state.inline_calls.set(state.inline_calls.get() + 1);

                    InvokeResult::Error(PANICKED.into())
                }
            };

            crate::runtime::settle_invoke(
                scope,
                callback_id,
                &state.callbacks,
                &state.error_callbacks,
                result,
            );
        },
    )
    .unwrap();

    register_fn!(scope, "__nativeBindingInvoke", native_binding_invoke_fn);
}
