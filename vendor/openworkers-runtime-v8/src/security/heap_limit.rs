//! Heap limit protection for V8 isolates.
//!
//! This module provides protection against V8 OOM crashes by intercepting
//! near-heap-limit conditions and terminating execution gracefully instead
//! of letting V8 call `FatalProcessOutOfMemory` which kills the entire process.
//!
//! ## How it works
//!
//! When V8's heap approaches the configured limit, it calls our callback.
//! The callback calls `terminate_execution()` and returns a slightly increased
//! limit (+2 MB headroom). The headroom is critical: V8 only checks the
//! termination flag when returning to JS execution, not during GC. Without it,
//! V8 sees "no room given" and calls `FatalProcessOutOfMemory` (process crash).
//!
//! This prevents a single misbehaving worker from crashing the entire runner.
//!
//! ## OOM Handler
//!
//! For allocations outside V8's managed heap (like ICU), we also install an
//! OOM error handler that logs the error before V8 aborts.

use std::ffi::{c_char, c_void};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use v8::IsolateHandle;

/// The exit code of a process that ended because V8 could not make an
/// allocation (VENDORED.md, patch 18): the one code the host reads as "out of
/// memory", whichever of V8's ways of ending it was taken.
pub const OUT_OF_MEMORY_EXIT_CODE: i32 = 120;

/// State passed to the near-heap-limit callback.
///
/// This struct is heap-allocated and passed to V8 as a raw pointer.
/// It must be kept alive for the lifetime of the isolate.
pub struct HeapLimitState {
    /// Handle to terminate execution (thread-safe)
    pub isolate_handle: IsolateHandle,
    /// Flag to signal that memory limit was hit
    pub memory_limit_hit: Arc<AtomicBool>,
    /// Number of times the callback has been invoked
    pub invocation_count: AtomicU32,
    /// Maximum heap size in bytes (absolute limit)
    pub max_heap_bytes: usize,
}

impl HeapLimitState {
    /// Create a new heap limit state.
    pub fn new(
        isolate_handle: IsolateHandle,
        memory_limit_hit: Arc<AtomicBool>,
        max_heap_bytes: usize,
    ) -> Self {
        Self {
            isolate_handle,
            memory_limit_hit,
            invocation_count: AtomicU32::new(0),
            max_heap_bytes,
        }
    }
}

/// Headroom given to V8 after calling `terminate_execution()`.
///
/// V8 only checks the termination flag when returning to JS execution.
/// If we return the same `current_heap_limit`, V8 considers the allocation
/// failed and goes straight to `FatalProcessOutOfMemory` (process crash).
/// By returning a higher limit, V8 can complete the pending allocation,
/// return to JS, and see the termination flag.
///
/// Patch 58: 16 MB, not 2 MB. On the last-resort path V8 raises the limit by
/// what this returns and retries the allocation once, against the old
/// generation's capacity, which may already be past the limit by more than
/// 2 MB (a heap filled with 64 KB arrays: the engine process ended in
/// `CALL_AND_RETRY_LAST` with 2 MB and the request ended at its limit with
/// 16 MB). The likely reason, not verified: objects promoted from the young
/// generation (semi-spaces of up to 8 MB, `v8_helpers::MAX_YOUNG_GENERATION`)
/// are not held to the limit.
const TERMINATION_HEADROOM: usize = 16 * 1024 * 1024;

/// What each later call of the callback adds, once the limit is past the
/// initial one and [`TERMINATION_HEADROOM`]: the 2 MB it always was.
const LATER_HEADROOM: usize = 2 * 1024 * 1024;

/// The most the limit is raised past the initial one while a request ended
/// for memory unwinds.
const MOST_HEADROOM: usize = 32 * 1024 * 1024;

/// Near-heap-limit callback for V8.
///
/// This callback is invoked when V8's heap is approaching its limit.
/// On first call, terminates execution and gives V8 a small headroom
/// so it can unwind back to JS where `terminate_execution()` takes effect.
///
/// # Safety
///
/// This function is called from V8's internals. The `data` pointer must be
/// a valid pointer to a `HeapLimitState` that outlives the isolate.
pub unsafe extern "C" fn near_heap_limit_callback(
    data: *mut c_void,
    current_heap_limit: usize,
    initial_heap_limit: usize,
) -> usize {
    // SAFETY: data is a valid pointer to HeapLimitState, passed from install_heap_limit_callback
    let state = unsafe { &*(data as *const HeapLimitState) };

    let count = state.invocation_count.fetch_add(1, Ordering::SeqCst);

    tracing::warn!(
        "Near heap limit callback invoked (count: {}, current: {} MB, max: {} MB)",
        count + 1,
        current_heap_limit / (1024 * 1024),
        state.max_heap_bytes / (1024 * 1024)
    );

    // Set the memory limit flag so the runner knows why execution stopped
    state.memory_limit_hit.store(true, Ordering::SeqCst);

    // Terminate execution gracefully instead of letting V8 crash
    state.isolate_handle.terminate_execution();

    tracing::error!(
        "Heap limit exhausted after {} callbacks, terminating execution",
        count + 1
    );

    // CRITICAL: Always return more than current_heap_limit.
    // V8 does not check terminate_execution() during GC — only when returning
    // to JS. If we return <= current_heap_limit, V8 sees "no room given" and
    // calls FatalProcessOutOfMemory, crashing the entire process.
    // The headroom lets V8 complete the pending allocation and unwind to JS.
    // Patch 58: the first raise is to the initial limit and
    // `TERMINATION_HEADROOM`, which the last-resort retry needs; then a step
    // of `LATER_HEADROOM` each time, as before, up to `MOST_HEADROOM` past
    // the initial limit. Past that the limit is not raised, and V8 ends the
    // process: code that goes on allocating while it unwinds (an allocation
    // retried in a `catch`) is not given memory without end.
    let first = initial_heap_limit.saturating_add(TERMINATION_HEADROOM);
    let most = initial_heap_limit.saturating_add(MOST_HEADROOM);
    if current_heap_limit < first {
        first
    } else if current_heap_limit < most {
        current_heap_limit + LATER_HEADROOM
    } else {
        current_heap_limit
    }
}

/// OOM error handler for V8 isolates.
///
/// Called when V8 or ICU runs out of memory. By the time this is called,
/// V8 is in an unrecoverable state. We log the error for debugging.
///
/// Note: This handler cannot prevent the crash - it's just for better error reporting.
/// The actual prevention is done via the near-heap-limit callback for V8 heap,
/// but ICU allocations are outside our control.
unsafe extern "C" fn oom_error_handler(location: *const c_char, details: &v8::OomDetails) {
    let location_str = if location.is_null() {
        "unknown"
    } else {
        // SAFETY: V8 passes a valid C string
        unsafe { std::ffi::CStr::from_ptr(location) }
            .to_str()
            .unwrap_or("invalid utf8")
    };

    let detail_str = if details.detail.is_null() {
        ""
    } else {
        // SAFETY: V8 passes a valid C string
        unsafe { std::ffi::CStr::from_ptr(details.detail as *const c_char) }
            .to_str()
            .unwrap_or("")
    };

    let oom_type = if details.is_heap_oom {
        "JavaScript heap"
    } else {
        "process/external memory"
    };

    tracing::error!(
        "V8 OOM at {}: {} out of memory{}{}",
        location_str,
        oom_type,
        if detail_str.is_empty() { "" } else { ": " },
        detail_str
    );

    // V8 ends the process after this returns, by `abort`: a signal, which
    // the host cannot tell from a fault. End it with the code that says out
    // of memory instead.
    // SAFETY: `_exit` ends the process at once and returns never.
    unsafe { libc::_exit(OUT_OF_MEMORY_EXIT_CODE) }
}

/// V8's own fatal error handler (the process-wide one: `V8_Fatal`, which every
/// failed check and every `FATAL(..)` of V8 goes through). It is given a text
/// and nothing else; V8 offers no fact apart from the text for the places that
/// end in it (read in `openworkers-v8` 152.2.0, `v8/src`):
///
/// - `base/hashmap.h` `FATAL("Out of memory: HashMap::Initialize")`;
/// - `objects/intl-objects.cc` `FATAL("Fatal JavaScript invalid size error when
///   adding element")` and `runtime/runtime-internal.cc` `FATAL("Invalid size")`;
/// - `api/api.cc` `FATAL("API fatal error handler returned after process out
///   of memory")` (after an OOM callback that returned: ours never does) and
///   `heap/cppgc-internal/platform.cc` `FATAL("Custom out of memory handler
///   should not have returned")`.
///
/// The places that give a fact without a text do not come here: V8's
/// `FatalProcessOutOfMemory` (`api/api.cc`) calls the isolate's OOM callback
/// (`Isolate::SetOOMErrorHandler`, [`oom_error_handler`] above, installed on
/// every isolate this runtime makes), and, with no isolate current, the
/// process-wide `V8::SetFatalMemoryErrorCallback`, which the `v8` crate does
/// not expose (no binding in `src/binding.cc`). `FatalNoSecurityImpact("Fatal
/// JavaScript invalid size error ..")` (`heap/factory-base.cc`,
/// `objects/fixed-array-inl.h` and others) and `base::FatalOOM` end the process
/// by abort or `exit(-1)` without calling any handler, so no text reaches
/// here for them. Hence the texts below stay: `out of memory` covers the
/// first and the last two places, `invalid size` the next two.
fn fatal_error_handler(_file: &str, _line: i32, message: &str) {
    let text = message.to_ascii_lowercase();
    if text.contains("out of memory")
        || text.contains("invalid size")
        || text.contains("allocation failed")
    {
        // SAFETY: `_exit` ends the process at once and returns never.
        unsafe { libc::_exit(OUT_OF_MEMORY_EXIT_CODE) }
    }
}

fn install_fatal_error_handler() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| v8::V8::set_fatal_error_handler(fatal_error_handler));
}

/// Install heap limit protection on an isolate.
///
/// This must be called after isolate creation but before any JavaScript execution.
/// The returned `Box<HeapLimitState>` must be kept alive for the lifetime of the isolate.
///
/// Installs:
/// 1. Near-heap-limit callback - terminates execution before V8 heap OOM
/// 2. OOM error handler - logs errors for ICU/external memory OOM
///
/// # Example
///
/// ```ignore
/// let mut isolate = v8::Isolate::new(params);
/// let heap_state = install_heap_limit_callback(&mut isolate, memory_limit_hit, max_heap_bytes);
/// // ... use isolate ...
/// // heap_state dropped when isolate is dropped
/// ```
pub fn install_heap_limit_callback(
    isolate: &mut v8::Isolate,
    memory_limit_hit: Arc<AtomicBool>,
    max_heap_bytes: usize,
) -> Box<HeapLimitState> {
    let state = Box::new(HeapLimitState::new(
        isolate.thread_safe_handle(),
        memory_limit_hit,
        max_heap_bytes,
    ));

    let state_ptr = &*state as *const HeapLimitState as *mut c_void;

    // Install near-heap-limit callback for V8 managed heap
    isolate.add_near_heap_limit_callback(near_heap_limit_callback, state_ptr);

    // Install OOM error handler for external memory (ICU, etc.)
    // This won't prevent the crash but provides better error reporting
    isolate.set_oom_error_handler(oom_error_handler);
    install_fatal_error_handler();

    state
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_heap_limit_state_creation() {
        // Initialize V8 platform first
        crate::platform::get_platform();

        let memory_limit_hit = Arc::new(AtomicBool::new(false));

        // Create a minimal isolate to get an IsolateHandle
        let isolate = crate::v8_helpers::new_isolate(Default::default());
        let handle = isolate.thread_safe_handle();

        let state = HeapLimitState::new(handle, memory_limit_hit.clone(), 128 * 1024 * 1024);

        assert_eq!(state.invocation_count.load(Ordering::SeqCst), 0);
        assert_eq!(state.max_heap_bytes, 128 * 1024 * 1024);
        assert!(!state.memory_limit_hit.load(Ordering::SeqCst));
    }

    #[test]
    fn test_heap_limit_callback_is_installed() {
        use std::pin::pin;

        // Initialize V8 platform first
        crate::platform::get_platform();

        let memory_limit_hit = Arc::new(AtomicBool::new(false));

        // Create isolate with heap limits
        let params = v8::CreateParams::default().heap_limits(4 * 1024 * 1024, 32 * 1024 * 1024);
        let mut isolate = crate::v8_helpers::new_isolate(params);

        // Install heap limit callback
        let heap_state = install_heap_limit_callback(
            &mut isolate,
            Arc::clone(&memory_limit_hit),
            32 * 1024 * 1024,
        );

        // Verify the state is initialized correctly
        assert_eq!(heap_state.invocation_count.load(Ordering::SeqCst), 0);
        assert_eq!(heap_state.max_heap_bytes, 32 * 1024 * 1024);
        assert!(!memory_limit_hit.load(Ordering::SeqCst));

        // Run some simple JS to verify isolate works
        let scope = pin!(v8::HandleScope::new(&mut isolate));
        let mut scope = scope.init();
        let context = v8::Context::new(&scope, Default::default());
        let scope = &mut v8::ContextScope::new(&mut scope, context);

        let code = v8::String::new(scope, "1 + 1").unwrap();
        let script = v8::Script::compile(scope, code, None).unwrap();
        let result = script.run(scope).unwrap();

        assert_eq!(result.int32_value(scope).unwrap(), 2);
    }
}
