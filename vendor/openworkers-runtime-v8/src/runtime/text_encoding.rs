use crate::v8_helpers::throw_range_error;
use v8;

/// How many input bytes one piece of a decode takes before the request's
/// termination is looked at: a native that runs cannot be cut otherwise
/// (vendor/VENDORED.md, patch 37).
const DECODE_CHUNK: usize = 64 * 1024;

/// Native TextEncoder.encode: string → Uint8Array (UTF-8)
///
/// V8's `to_rust_string_lossy` replaces lone surrogates with U+FFFD,
/// giving us valid UTF-8 by default. No manual surrogate handling needed.
fn text_encode(
    scope: &mut v8::PinScope,
    args: v8::FunctionCallbackArguments,
    mut rv: v8::ReturnValue,
) {
    // The text: the standard's conversion, then the text bound (64 MiB) before
    // the copy to the host; the guest's own throw is the answer.
    let Some(input) = crate::v8_helpers::text_arg(scope, &args, 0) else {
        return;
    };

    // The result is a buffer of the request's: the room it needs is asked for
    // before the bytes are copied (vendor/VENDORED.md, patch 36).
    let len = input.len();

    if !crate::v8_helpers::would_fit_now(scope, len) {
        let message = crate::v8_helpers::buffer_bound_message(scope);
        crate::v8_helpers::throw_range_error(scope, &message);
        return;
    }

    let bytes = input.into_bytes();
    let Some(buffer) = crate::v8_helpers::array_buffer_or_range_error(scope, bytes) else {
        return;
    };
    let array = v8::Uint8Array::new(scope, buffer, 0, len).unwrap();

    rv.set(array.into());
}

/// Native TextDecoder.decode: (Uint8Array, encoding) → string
///
/// Uses `encoding_rs` for spec-compliant decoding with proper U+FFFD
/// replacement for invalid sequences. Supports all Encoding Standard labels.
fn text_decode(
    scope: &mut v8::PinScope,
    args: v8::FunctionCallbackArguments,
    mut rv: v8::ReturnValue,
) {
    // arg0: Uint8Array or ArrayBuffer
    // arg1: encoding label (string)
    // arg2: fatal (bool) — if true, throw on invalid sequences instead of replacing

    let input = args.get(0);

    if input.is_null_or_undefined() {
        let empty = v8::String::new(scope, "").unwrap();
        rv.set(empty.into());
        return;
    }

    // Extract bytes from TypedArray or ArrayBuffer, copied at most the
    // request's buffer bound's worth: a view on a `WebAssembly.Memory` can be
    // larger, and is refused with a RangeError before a byte is copied
    // (blackbox/CONTRACT.md, "Bounds decided before the allocation").
    let bytes = match crate::v8_helpers::buffer_source_bytes(scope, input) {
        Ok(bytes) => bytes,
        Err(crate::v8_helpers::CopyRefusal::NotBytes(_)) => {
            let msg =
                v8::String::new(scope, "TextDecoder.decode: input must be a BufferSource").unwrap();
            let exc = v8::Exception::type_error(scope, msg);
            scope.throw_exception(exc);
            return;
        }
        Err(crate::v8_helpers::CopyRefusal::Threw) => return,
    };

    // Get encoding label
    let encoding_label = if args.length() > 1 && !args.get(1).is_undefined() {
        // A name: a string of at most 1 KiB, never a view's numbers.
        let Some(label) = crate::v8_helpers::name_arg(scope, &args, 1) else {
            return;
        };
        label
    } else {
        "utf-8".to_string()
    };

    // Get fatal flag
    let fatal = if args.length() > 2 {
        args.get(2).boolean_value(scope)
    } else {
        false
    };

    // Look up encoding
    let encoding = match encoding_rs::Encoding::for_label(encoding_label.as_bytes()) {
        Some(enc) => enc,
        None => {
            let msg = v8::String::new(
                scope,
                &format!(
                    "TextDecoder: '{}' is not a supported encoding",
                    encoding_label
                ),
            )
            .unwrap();
            let exc = v8::Exception::range_error(scope, msg);
            scope.throw_exception(exc);
            return;
        }
    };

    // The decoded text is the engine's string, and the host builds it in a
    // UTF-8 buffer first: a text the request has no room for is refused before
    // the decode works (blackbox/CONTRACT.md, "Bounds decided before the
    // allocation": a native decides the bound before it allocates). A run of
    // bytes the encoding refuses decodes at a few microseconds a byte, and a
    // native cannot be cut while it runs, so the bound is what keeps the
    // request inside its limits.
    let latin1 = bytes.iter().all(|byte| *byte < 0x80);

    if !crate::v8_helpers::text_room_for(scope, bytes.len(), latin1) {
        throw_range_error(
            scope,
            "the decoded text would not fit the request's room",
        );
        return;
    }

    let mut decoder = encoding.new_decoder_without_bom_handling();
    let mut result = String::new();
    let mut had_errors = false;

    // Decoded a piece at a time, looking at the request's termination between
    // pieces: a long decode (much of it invalid bytes) is cut at the request's
    // CPU limit instead of running to its own end. The decoder writes only
    // into the string's spare capacity and never grows it (it answers
    // `OutputFull`), so each piece's spare room is sized for its worst case and
    // what it did not take is given back to it: the text is never cut.
    for (at, chunk) in bytes.chunks(DECODE_CHUNK).enumerate() {
        let last = (at + 1).saturating_mul(DECODE_CHUNK) >= bytes.len();
        let mut rest = chunk;

        loop {
            let room = decoder
                .max_utf8_buffer_length(rest.len())
                .unwrap_or_else(|| rest.len().saturating_mul(3).saturating_add(4))
                .saturating_add(4);
            result.reserve(room);

            let (codec, read, replaced) = decoder.decode_to_string(rest, &mut result, last);
            had_errors |= replaced;
            rest = rest.get(read..).unwrap_or(&[]);

            if codec == encoding_rs::CoderResult::InputEmpty {
                break;
            }
        }

        // V8's termination is only seen at a JavaScript boundary; the turn's
        // own flag, on this thread, is what a native that runs can see
        // (vendor/VENDORED.md, patch 39).
        if scope.is_execution_terminating() || crate::security::turn_limit_reached() {
            return;
        }
    }

    if fatal && had_errors {
        let msg = v8::String::new(scope, "TextDecoder: invalid byte sequence").unwrap();
        let exc = v8::Exception::type_error(scope, msg);
        scope.throw_exception(exc);
        return;
    }

    // A string longer than the engine's longest can only come of a decode the
    // engine cannot hold (the input is at most the request's buffer bound):
    // refuse it as a bound, rather than let `String::new` end the program
    // (blackbox/CONTRACT.md, "Bounds decided before the allocation").
    let Some(v8_str) = v8::String::new(scope, &result) else {
        throw_range_error(
            scope,
            "the decoded text is longer than the engine's longest string",
        );
        return;
    };
    rv.set(v8_str.into());
}

/// Register the encoding ops.
///
/// Must be called at runtime (not in snapshot) because native functions
/// can't be serialized by the V8 snapshot creator.
pub fn setup_text_encoding_natives(scope: &mut v8::PinScope) {
    let encode_fn = v8::Function::new(scope, text_encode).unwrap();
    crate::runtime::bindings::register_op(scope, "textEncode", encode_fn.into());

    let decode_fn = v8::Function::new(scope, text_decode).unwrap();
    crate::runtime::bindings::register_op(scope, "textDecode", decode_fn.into());
}
