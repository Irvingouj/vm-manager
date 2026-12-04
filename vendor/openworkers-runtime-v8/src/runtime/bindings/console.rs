use super::state::{ConsoleState, LogCallback};
use openworkers_core::{LogLevel, OperationsHandle};
use std::rc::Rc;
use std::sync::Arc;
use v8;

/// Create a LogCallback from an OperationsHandle.
///
/// This creates a callback that calls ops.handle_log() directly,
/// bypassing the scheduler for guaranteed log delivery.
pub fn log_callback_from_ops(ops: &OperationsHandle) -> LogCallback {
    let ops = ops.clone();
    Arc::new(move |level, message| {
        ops.handle_log(level, message);
    })
}

/// Native console log function
/// Args: level (i32), message (a string)
///
/// Bypasses the scheduler and calls the log callback directly.
/// This is necessary because the scheduler runs via spawn_local on the same
/// thread as JS execution. When JS runs synchronously without yielding,
/// the scheduler never gets a chance to process Log messages before the
/// worker terminates. By calling the callback directly, logs are guaranteed
/// to be sent before the worker completes.
///
/// Patched (vendor/VENDORED.md, patch 63): the line is read out of the
/// isolate here, to the 65,536 bytes of a printed line and the one character
/// after them (`v8_helpers::read_to`), whoever calls this native: a line of
/// 32 MiB costs the copy of the bound, never of the line. The host cuts it
/// at the bound and says that it was cut (`boundary::cut_line`).
#[glue_v8::method(state = Rc<ConsoleState>)]
fn console_log(
    scope: &mut v8::PinScope,
    state: &Rc<ConsoleState>,
    level: i32,
    message: v8::Local<v8::Value>,
) {
    let Some(line) =
        crate::v8_helpers::read_value_to(scope, message, crate::v8_helpers::PRINTED_TEXT_BYTES)
    else {
        crate::v8_helpers::throw_type_error(scope, "a printed line must be a string");
        return;
    };
    let message = line.text;
    let log_level = match level {
        0 => LogLevel::Error,
        1 => LogLevel::Warn,
        2 => LogLevel::Info,
        3 => LogLevel::Debug,
        4 => LogLevel::Trace,
        // Patched (vendor/VENDORED.md): console.log reaches the host as Log,
        // not as Info, so the host can tell the two apart.
        5 => LogLevel::Log,
        _ => LogLevel::Info,
    };

    // Call log callback directly - bypasses scheduler for guaranteed delivery
    (state.log_callback)(log_level, message);
}

pub fn setup_console(scope: &mut v8::PinScope, log_callback: LogCallback) {
    // Create state (passed via FunctionTemplate data)
    let state = Rc::new(ConsoleState { log_callback });

    // Keeps the Rc alive for the context; the templates below only borrow it.
    crate::context_slots::set(scope, state.clone());

    // Register native console_log using generated template
    let console_log_fn = console_log_v8_template(scope, &state)
        .get_function(scope)
        .unwrap();
    register_fn!(scope, "__console_log", console_log_fn);

    // Setup console object using JS that calls __console_log
    exec_js!(
        scope,
        r#"
        // A line is read out of the isolate to its bound by the native
        // itself (vendor/VENDORED.md, patch 63, which replaced patch 59's
        // cut here): one mechanism, in the host, that the code's own call
        // of __console_log meets as well.
        function __formatArg(a) {
            if (a instanceof Error) {
                return a.stack || (a.name + ': ' + a.message);
            }

            if (typeof a === 'object' && a !== null) {
                try {
                    return JSON.stringify(a);
                } catch (e) {
                    return String(a);
                }
            }

            return String(a);
        }

        globalThis.console = {
            log: function(...args) {
                __console_log(5, args.map(__formatArg).join(' '));
            },
            info: function(...args) {
                __console_log(2, args.map(__formatArg).join(' '));
            },
            warn: function(...args) {
                __console_log(1, args.map(__formatArg).join(' '));
            },
            error: function(...args) {
                __console_log(0, args.map(__formatArg).join(' '));
            },
            debug: function(...args) {
                __console_log(3, args.map(__formatArg).join(' '));
            },
            trace: function(...args) {
                __console_log(4, args.map(__formatArg).join(' '));
            }
        };
    "#
    );
}
