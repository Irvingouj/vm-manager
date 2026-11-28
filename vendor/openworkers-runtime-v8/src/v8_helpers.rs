//! V8 helper functions for cross-feature compatibility.
//!
//! This module provides helper functions that abstract over V8 API differences
//! between sandbox and non-sandbox modes.

use std::sync::Arc;

use openworkers_core::RuntimeLimits;

#[cfg(not(feature = "sandbox"))]
use crate::security::CustomAllocator;

/// V8 rounds a semi-space down to a power of two, so this buys 8 MB semi-spaces.
/// Deriving it from `heap_max_mb` instead leaves 4 MB and costs GC throughput on
/// allocation-heavy handlers.
const MAX_YOUNG_GENERATION: usize = 24 * 1024 * 1024;

/// Isolate creation parameters for a worker heap.
///
/// `heap_max_mb` bounds the JS heap of the isolate, and its ArrayBuffers
/// apart. A process-wide `--max-old-space-size` (OW_V8_FLAGS) overrides the
/// JS heap part.
pub fn worker_create_params(
    limits: &RuntimeLimits,
    #[cfg(not(feature = "sandbox"))] allocator: &Arc<CustomAllocator>,
) -> v8::CreateParams {
    let heap_max = limits.heap_max_mb * 1024 * 1024;

    let params = v8::CreateParams::default()
        .heap_limits(limits.heap_initial_mb * 1024 * 1024, heap_max)
        // Never hand a worker more young space than its whole declared heap.
        .set_max_young_generation_size_in_bytes(MAX_YOUNG_GENERATION.min(heap_max))
        .allow_atomics_wait(false);

    // ArrayBuffers live outside the V8 heap, so the cap needs its own allocator.
    #[cfg(not(feature = "sandbox"))]
    let params = params.array_buffer_allocator(Arc::clone(allocator).into_v8_allocator());

    params
}

/// The bytes of `data` as an ArrayBuffer, allocated through the isolate's own
/// ArrayBuffer allocator so that it counts against the request's buffer bound
/// exactly as a buffer the code makes does, and is given back when it is
/// collected (blackbox/CONTRACT.md, "Bounds decided before the allocation").
///
/// `None` when it would pass the bound: nothing is allocated, and the caller
/// throws the `RangeError` (`throw_range_error`).
pub fn create_array_buffer_from_vec<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    data: Vec<u8>,
) -> Option<v8::Local<'s, v8::ArrayBuffer>> {
    let len = data.len();
    if len == 0 {
        return Some(v8::ArrayBuffer::new(scope, 0));
    }

    // Only what the code still holds counts (blackbox/CONTRACT.md, "Bounds
    // decided before the allocation"): a buffer nothing refers to any more is
    // garbage the engine has not collected yet, and one collection is asked for
    // before the call is refused.
    if !would_fit_now(scope, len) {
        return None;
    }

    // V8 allocates it through the allocator (which counts it) and zeroes it;
    // the bytes copied in are the ones the host made.
    let buffer = v8::ArrayBuffer::new(scope, len);
    let store = buffer.get_backing_store();
    if let Some(ptr) = store.data() {
        // SAFETY: the backing store was just created for this buffer, of this
        // length, and no other handle to it exists yet.
        let dest = ptr.as_ptr() as *mut u8;
        unsafe {
            std::ptr::copy_nonoverlapping(data.as_ptr(), dest, len);
        }
    }

    Some(buffer)
}

/// The most bytes one copy out of a guest's view may take when the context
/// cannot say: the request's buffer bound (64 MiB), as this platform sets it.
const DEFAULT_COPY_BOUND: usize = 64 * 1024 * 1024;

/// Why the bytes of a guest's view were not copied.
pub enum CopyRefusal {
    /// The value is not the kind of buffer the op takes; the op answers it as
    /// it always did (a `TypeError`, or a value of its own).
    NotBytes(&'static str),
    /// The view is larger than the copy bound: the `RangeError` is thrown, and
    /// the caller must return at once and throw nothing else.
    Threw,
}

/// The most bytes one copy out of a guest's view may take: the request's
/// buffer bound. A view can be larger than it without the code making a
/// buffer — a view on a `WebAssembly.Memory` is not one of the request's
/// buffers — so the size is checked before a byte is copied
/// (blackbox/CONTRACT.md, "Bounds decided before the allocation", "A native
/// that copies what it is given").
pub fn copy_bound(scope: &mut v8::PinScope) -> usize {
    #[cfg(not(feature = "sandbox"))]
    if let Some(budget) = crate::context_slots::get::<crate::security::BufferBudget>(scope) {
        return budget.allocator.max_bytes();
    }

    DEFAULT_COPY_BOUND
}

/// The most bytes a name a native reads may have: an algorithm, a format, an
/// encoding's label, a key's use (blackbox/CONTRACT.md, "Bounds decided before
/// the allocation": "a name ... at most 1 KiB").
pub const MAX_NAME_BYTES: usize = 1024;

/// The name at argument `index`, or `None` with the `TypeError` thrown. The
/// value must already be a string: the glue or the shared surface above the
/// native has made the standard's conversion, so a typed array (a 65 MiB view
/// included) is never turned into a string of its numbers here. A string
/// longer than [`MAX_NAME_BYTES`] is refused with its length, and nothing is
/// copied to the host.
pub fn name_arg(
    scope: &mut v8::PinScope,
    args: &v8::FunctionCallbackArguments,
    index: i32,
) -> Option<String> {
    let Ok(name) = v8::Local::<v8::String>::try_from(args.get(index)) else {
        throw_type_error(
            scope,
            &format!("argument {index} is a name and must be a string"),
        );
        return None;
    };

    let len = name.utf8_length(scope);

    if len > MAX_NAME_BYTES {
        throw_type_error(
            scope,
            &format!(
                "a name is at most {MAX_NAME_BYTES} bytes; argument {index} is {len}"
            ),
        );
        return None;
    }

    Some(name.to_rust_string_lossy(scope))
}

/// The text at argument `index`, converted as the standard converts it (a
/// value that is not a string is `toString`'d, and a throw is the code's own),
/// or `None` with the `RangeError` thrown: a text longer than the request's
/// buffer bound (64 MiB) is refused before it is copied to the host
/// (blackbox/CONTRACT.md, "Bounds decided before the allocation": "a text it
/// is to encode or hash is at most the same 64 MiB").
pub fn text_arg(
    scope: &mut v8::PinScope,
    args: &v8::FunctionCallbackArguments,
    index: i32,
) -> Option<String> {
    let Some(text) = args.get(index).to_string(scope) else {
        return None;
    };

    let len = text.utf8_length(scope);
    let bound = copy_bound(scope);

    if len > bound {
        throw_range_error(
            scope,
            &format!("a text is at most {bound} bytes; this one is {len}"),
        );
        return None;
    }

    Some(text.to_rust_string_lossy(scope))
}

/// The most bytes a string a native makes may add to the request, its UTF-8
/// buffer and the engine's own string together: half of the 128 MiB one request
/// may grow the program by, less a margin for the rest of the request.
const TEXT_ROOM: usize = 96 * 1024 * 1024;

/// Whether a text of at most `chars` characters may be made now, the bound
/// decided before the decode allocates it (blackbox/CONTRACT.md, "Bounds
/// decided before the allocation": a native decides the bound before it
/// allocates). `latin1` says every character will be Latin-1: the host's UTF-8
/// buffer then takes a byte a character and the engine's string one; otherwise
/// the worst case of both is taken (three and two). The engine's own room (its
/// heap limit less what is used) must hold its string too.
///
/// A decode of bytes the encoding refuses runs at a few microseconds a byte in
/// `encoding_rs` (64 µs a byte for a run of `0xff`), and a request's limits
/// cannot cut a native, so this bound is what keeps such a request inside them.
pub fn text_room_for(scope: &mut v8::PinScope, chars: usize, latin1: bool) -> bool {
    let (utf8, engine) = if latin1 {
        (chars, chars)
    } else {
        (chars.saturating_mul(3), chars.saturating_mul(2))
    };

    if utf8.saturating_add(engine) > TEXT_ROOM {
        return false;
    }

    let stats = scope.get_heap_statistics();

    engine <= stats.heap_size_limit().saturating_sub(stats.used_heap_size())
}

/// The bytes of a `Uint8Array` argument (the crypto ops take one), copied at
/// most [`copy_bound`]'s worth: past it the `RangeError` is thrown and nothing
/// is copied.
pub fn uint8_array_bytes(
    scope: &mut v8::PinScope,
    value: v8::Local<v8::Value>,
) -> Result<Vec<u8>, CopyRefusal> {
    let Ok(array) = v8::Local::<v8::Uint8Array>::try_from(value) else {
        return Err(CopyRefusal::NotBytes("a Uint8Array"));
    };
    let len = array.byte_length();
    let mut bytes = copy_room(scope, len)?;
    array.copy_contents(&mut bytes);

    Ok(bytes)
}

/// The bytes of a typed array or an `ArrayBuffer` argument, copied at most
/// [`copy_bound`]'s worth: past it the `RangeError` is thrown and nothing is
/// copied.
pub fn buffer_source_bytes(
    scope: &mut v8::PinScope,
    value: v8::Local<v8::Value>,
) -> Result<Vec<u8>, CopyRefusal> {
    if let Ok(view) = v8::Local::<v8::ArrayBufferView>::try_from(value) {
        let len = view.byte_length();
        let mut bytes = copy_room(scope, len)?;
        view.copy_contents(&mut bytes);

        return Ok(bytes);
    }

    if let Ok(buffer) = v8::Local::<v8::ArrayBuffer>::try_from(value) {
        let len = buffer.byte_length();
        let mut bytes = copy_room(scope, len)?;
        let store = buffer.get_backing_store();
        for (at, cell) in store.iter().take(len).enumerate() {
            bytes[at] = cell.get();
        }

        return Ok(bytes);
    }

    Err(CopyRefusal::NotBytes("a BufferSource"))
}

/// `len` zeroed bytes to copy into, or the `RangeError` thrown when that many
/// would pass the copy bound. The size is decided here, before the `Vec` is
/// made.
fn copy_room(scope: &mut v8::PinScope, len: usize) -> Result<Vec<u8>, CopyRefusal> {
    let bound = copy_bound(scope);

    if len > bound {
        throw_range_error(
            scope,
            &format!(
                "a copy of {len} bytes is past the request's buffer bound of {bound} bytes; nothing was copied"
            ),
        );
        return Err(CopyRefusal::Threw);
    }

    Ok(vec![0u8; len])
}

/// The isolate a context runs in, for the one thing a native needs from it
/// that a scope does not offer: a collection, before a buffer the host makes
/// for the code is refused (blackbox/CONTRACT.md, "Bounds decided before the
/// allocation": only what the code still holds counts).
pub struct IsolateForCollection(pub v8::UnsafeRawIsolatePtr);

/// Whether `n` more bytes fit the request's buffer bound now, asking the engine
/// for one collection first when they do not: only what the code still holds
/// counts, and a reference the code let go moves no counter, so the engine has
/// to be asked what is garbage before the call is refused.
///
/// What bounds the collections is the request's CPU limit: a collection runs on
/// the turn's thread, and the enforcer reads that thread's CPU clock (and arms
/// a POSIX timer on the same clock), so a code that forces one collection after
/// another ends at its CPU limit.
///
/// This is the check a copy makes when the copy is to become a buffer of the
/// request's; a copy the host only reads is held to the bound alone
/// (`uint8_array_bytes`, `buffer_source_bytes`).
pub fn would_fit_now(scope: &mut v8::PinScope, n: usize) -> bool {
    #[cfg(not(feature = "sandbox"))]
    if let Some(budget) = crate::context_slots::get::<crate::security::BufferBudget>(scope) {
        if budget.allocator.would_fit(n) {
            return true;
        }

        collect_now(scope);

        return budget.allocator.would_fit(n);
    }

    true
}

/// Asks the engine to collect once what nothing refers to any more, so that a
/// buffer the code dropped is given back before a call is refused, as it would
/// be for a buffer the code makes itself.
fn collect_now(scope: &mut v8::PinScope) {
    let Some(isolate) = crate::context_slots::get::<IsolateForCollection>(scope) else {
        return;
    };

    // SAFETY: the pointer is the isolate running this callback: it is locked
    // and entered for the callback, and `v8::Isolate` is a handle, not an
    // owner (it has no `Drop`).
    let mut isolate = unsafe { v8::Isolate::from_raw_isolate_ptr(isolate.0) };
    isolate.low_memory_notification();
}

/// The ArrayBuffer for `data`, or `None` with the `RangeError` thrown: the
/// buffer the host was making for the code would pass the request's buffer
/// bound, so nothing was made (blackbox/CONTRACT.md, "Bounds decided before
/// the allocation").
pub fn array_buffer_or_range_error<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    data: Vec<u8>,
) -> Option<v8::Local<'s, v8::ArrayBuffer>> {
    match create_array_buffer_from_vec(scope, data) {
        Some(buffer) => Some(buffer),
        None => {
            let message = buffer_bound_message(scope);
            throw_range_error(scope, &message);
            None
        }
    }
}

/// The bytes of a guest's view as an `ArrayBuffer` of the request's own: the
/// copy's size is checked against the copy bound and against the room the
/// request's buffers have left BEFORE the `Vec` is made, and either refusal is
/// the `RangeError` (blackbox/CONTRACT.md, "Bounds decided before the
/// allocation"). `NotBytes` is the value not being a buffer source.
pub fn copy_into_array_buffer<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    value: v8::Local<v8::Value>,
) -> Result<Option<v8::Local<'s, v8::ArrayBuffer>>, CopyRefusal> {
    let len = if let Ok(view) = v8::Local::<v8::ArrayBufferView>::try_from(value) {
        view.byte_length()
    } else if let Ok(buffer) = v8::Local::<v8::ArrayBuffer>::try_from(value) {
        buffer.byte_length()
    } else {
        return Err(CopyRefusal::NotBytes("a BufferSource"));
    };

    if len > copy_bound(scope) {
        let message = format!(
            "a copy of {len} bytes is past the request's buffer bound of {} bytes; nothing was copied",
            copy_bound(scope)
        );
        throw_range_error(scope, &message);
        return Err(CopyRefusal::Threw);
    }

    // The copy becomes a buffer of the request's: what the code already holds
    // counts, and the room is asked for before the copy is made.
    if !would_fit_now(scope, len) {
        let message = buffer_bound_message(scope);
        throw_range_error(scope, &message);
        return Err(CopyRefusal::Threw);
    }

    let bytes = buffer_source_bytes(scope, value)?;

    Ok(array_buffer_or_range_error(scope, bytes))
}

/// What the `RangeError` of [`array_buffer_or_range_error`] says: the bound the
/// request's buffers are held to, as the isolate's allocator has it.
pub fn buffer_bound_message(scope: &mut v8::PinScope) -> String {
    #[cfg(not(feature = "sandbox"))]
    if let Some(budget) = crate::context_slots::get::<crate::security::BufferBudget>(scope) {
        return format!(
            "the request's buffers are bounded at {} MiB; this one would pass the bound, so nothing was made",
            budget.allocator.max_bytes() / (1024 * 1024)
        );
    }

    "the request's buffers are bounded; this one would pass the bound, so nothing was made"
        .to_string()
}

/// Throws a TypeError at the native call site, so a JS caller sees what the op
/// was given instead of a value the op chose for it.
pub(crate) fn throw_type_error(scope: &mut v8::PinScope, message: &str) {
    let message = v8::String::new(scope, message).unwrap();
    let exception = v8::Exception::type_error(scope, message);
    scope.throw_exception(exception);
}

/// Throws a plain Error: the arguments were right and the operation failed.
pub(crate) fn throw_error(scope: &mut v8::PinScope, message: &str) {
    let message = v8::String::new(scope, message).unwrap();
    let exception = v8::Exception::error(scope, message);
    scope.throw_exception(exception);
}

/// Throws a `DOMException` of `name` (the Web APIs' way to refuse an argument
/// or an operation), or a plain Error when the context has none.
pub(crate) fn throw_dom_exception(scope: &mut v8::PinScope, name: &str, message: &str) {
    let message = v8::String::new(scope, message).unwrap();
    let global = scope.get_current_context().global(scope);
    let key = v8::String::new(scope, "DOMException").unwrap();

    let ctor = global
        .get(scope, key.into())
        .and_then(|value| v8::Local::<v8::Function>::try_from(value).ok());

    let exception = match ctor {
        Some(ctor) => {
            let name = v8::String::new(scope, name).unwrap();
            match ctor.new_instance(scope, &[message.into(), name.into()]) {
                Some(exception) => exception.into(),
                // The constructor threw (the code replaced `DOMException`
                // with one that does): its exception is the answer, and no
                // second one is thrown over it.
                None => return,
            }
        }
        None => v8::Exception::error(scope, message),
    };

    scope.throw_exception(exception);
}

/// Throws a `RangeError`: the value was of a kind the op takes, but past a
/// bound decided before anything was allocated for it.
pub(crate) fn throw_range_error(scope: &mut v8::PinScope, message: &str) {
    let message = v8::String::new(scope, message).unwrap();
    let exception = v8::Exception::range_error(scope, message);
    scope.throw_exception(exception);
}

/// Throws what reading an argument with `serde_v8` found, or nothing: a value
/// whose own code (a getter, a Proxy trap, `toString`) threw while it was read
/// leaves its exception pending, and that one is the answer — a second throw
/// over a pending one is not allowed in every state (blackbox/CONTRACT.md,
/// "Arguments"). Every other failure is the TypeError `message` names.
pub(crate) fn throw_argument(scope: &mut v8::PinScope, error: &serde_v8::Error, message: &str) {
    if matches!(error, serde_v8::Error::PendingException) {
        return;
    }

    throw_type_error(scope, message);
}

/// Creates an isolate from the process snapshot. Every isolate alive in a
/// process has to come from the same snapshot: they share one read-only heap,
/// and an isolate from another snapshot reads it out of bounds (a libc++
/// hardening abort in `ReadReadOnlyHeapRef`).
pub(crate) fn new_isolate(params: v8::CreateParams) -> v8::OwnedIsolate {
    let params = match crate::platform::get_snapshot() {
        Some(snapshot) => params.snapshot_blob(snapshot.into()),
        None => params,
    };

    #[allow(clippy::disallowed_methods)]
    v8::Isolate::new(params)
}
