//! Compression Streams, the codecs the surface drives.
//!
//! A codec carries state between chunks, so it lives in the context's slots and
//! the surface holds only its id: an id from one worker cannot name another's
//! codec. `finish` and `drop` both release it, or a worker that abandons a
//! stream leaves its codec behind in a context the pool reuses.

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::Write;
use std::rc::Rc;

use crate::v8_helpers::throw_type_error;
use flate2::Compression;
use flate2::write::DeflateDecoder;
use flate2::write::DeflateEncoder;
use flate2::write::GzDecoder;
use flate2::write::GzEncoder;
use flate2::write::ZlibDecoder;
use flate2::write::ZlibEncoder;
use v8;

/// What one chunk's output may become (blackbox/CONTRACT.md, "Bounds decided
/// before the allocation"): a decompression of a small bomb writes no more,
/// and the codec stops at the bound rather than growing the `Vec` to whatever
/// the input decodes to.
const MAX_CHUNK_OUTPUT: usize = 16 * 1024 * 1024;

/// The most codecs one request may hold open at once, as it has streams of its
/// own. A codec ended, errored or cancelled gives its place back.
const MAX_CODECS: usize = 16;

/// Where a codec writes: a `Vec` that refuses to grow past its bound. The
/// error it answers names the bound, and the codec stops at it, so nothing
/// past the bound is ever built.
struct Bounded {
    bytes: Vec<u8>,
    limit: usize,
}

impl Bounded {
    fn new(limit: usize) -> Self {
        Self {
            bytes: Vec::new(),
            limit,
        }
    }
}

impl Write for Bounded {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let needed = self.bytes.len().saturating_add(buf.len());

        if needed > self.limit {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "a compression stream's chunk is at most 16 MiB (16,777,216 bytes); this one's output would pass it",
            ));
        }

        // Grow by exactly what this write needs: a `Vec` that doubles can hold
        // twice the bound, which the host must not build either.
        self.bytes
            .reserve_exact(needed.saturating_sub(self.bytes.len()));

        if self.bytes.capacity() > self.limit {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "a compression stream's chunk is at most 16 MiB (16,777,216 bytes); this one's output would pass it",
            ));
        }

        self.bytes.extend_from_slice(buf);

        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

enum Codec {
    ZlibEncode(ZlibEncoder<Bounded>),
    RawEncode(DeflateEncoder<Bounded>),
    GzipEncode(GzEncoder<Bounded>),
    ZlibDecode(ZlibDecoder<Bounded>),
    RawDecode(DeflateDecoder<Bounded>),
    GzipDecode(GzDecoder<Bounded>),
}

impl Codec {
    /// The three formats the standard names, in both directions. `deflate` is
    /// the zlib wrapper and `deflate-raw` the bare stream.
    fn new(format: &str, decompress: bool) -> Option<Self> {
        let level = Compression::default();
        let out = || Bounded::new(MAX_CHUNK_OUTPUT);

        Some(match (format, decompress) {
            ("deflate", false) => Self::ZlibEncode(ZlibEncoder::new(out(), level)),
            ("deflate-raw", false) => Self::RawEncode(DeflateEncoder::new(out(), level)),
            ("gzip", false) => Self::GzipEncode(GzEncoder::new(out(), level)),
            ("deflate", true) => Self::ZlibDecode(ZlibDecoder::new(out())),
            ("deflate-raw", true) => Self::RawDecode(DeflateDecoder::new(out())),
            ("gzip", true) => Self::GzipDecode(GzDecoder::new(out())),
            _ => return None,
        })
    }

    /// Whatever the codec can emit from `bytes`, which for a first small chunk
    /// is usually nothing, or the error that stopped it at the bound.
    fn push(&mut self, bytes: &[u8]) -> std::io::Result<Vec<u8>> {
        macro_rules! push_into {
            ($writer:expr) => {{
                $writer.write_all(bytes)?;

                Ok(std::mem::take(&mut $writer.get_mut().bytes))
            }};
        }

        match self {
            Self::ZlibEncode(w) => push_into!(w),
            Self::RawEncode(w) => push_into!(w),
            Self::GzipEncode(w) => push_into!(w),
            Self::ZlibDecode(w) => push_into!(w),
            Self::RawDecode(w) => push_into!(w),
            Self::GzipDecode(w) => push_into!(w),
        }
    }

    fn finish(self) -> std::io::Result<Vec<u8>> {
        match self {
            Self::ZlibEncode(w) => w.finish().map(|w| w.bytes),
            Self::RawEncode(w) => w.finish().map(|w| w.bytes),
            Self::GzipEncode(w) => w.finish().map(|w| w.bytes),
            Self::ZlibDecode(w) => w.finish().map(|w| w.bytes),
            Self::RawDecode(w) => w.finish().map(|w| w.bytes),
            Self::GzipDecode(w) => w.finish().map(|w| w.bytes),
        }
    }
}

/// One stream of the code's: its format, and the codec the first chunk
/// written to it opens (blackbox/CONTRACT.md, "Bounds decided before the
/// allocation": "A codec is opened by the first chunk written to its stream;
/// ... a stream nothing was written to holds none").
struct Stream {
    format: String,
    decompress: bool,
    codec: Option<Codec>,
}

/// The most streams one request may make at once, opened or not: a stream
/// nothing was written to holds no codec, but it is a place in this table, and
/// the table has a bound of its own (Rust rule 3).
const MAX_STREAMS: usize = 1024;

#[derive(Default)]
pub struct CompressionState {
    streams: RefCell<HashMap<u32, Stream>>,
    next_id: RefCell<u32>,
}

impl CompressionState {
    /// How many codecs are open right now.
    fn open(&self) -> usize {
        self.streams
            .borrow()
            .values()
            .filter(|stream| stream.codec.is_some())
            .count()
    }
}

/// The stream id an op was given, or a TypeError thrown in its place.
fn stream_id(scope: &mut v8::PinScope, value: v8::Local<v8::Value>) -> Option<u32> {
    if !value.is_uint32() {
        throw_type_error(scope, "a compression stream op takes a stream id");
        return None;
    }

    Some(value.uint32_value(scope).unwrap())
}

/// The bytes one chunk carries, copied at most the request's buffer bound's
/// worth (a view on a `WebAssembly.Memory` can be larger); past it the
/// `RangeError` is thrown and nothing is copied.
fn bytes_of(
    scope: &mut v8::PinScope,
    value: v8::Local<v8::Value>,
) -> Result<Vec<u8>, crate::v8_helpers::CopyRefusal> {
    crate::v8_helpers::buffer_source_bytes(scope, value)
}

fn as_uint8array<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    bytes: Vec<u8>,
) -> Option<v8::Local<'s, v8::Uint8Array>> {
    let len = bytes.len();
    let buffer = crate::v8_helpers::array_buffer_or_range_error(scope, bytes)?;

    Some(v8::Uint8Array::new(scope, buffer, 0, len).unwrap())
}

/// The codec table of the running context, created on first use.
fn state(scope: &mut v8::PinScope) -> Rc<CompressionState> {
    if let Some(state) = crate::context_slots::get::<CompressionState>(scope) {
        return state;
    }

    let state = Rc::new(CompressionState::default());
    crate::context_slots::set(scope, state.clone());

    state
}

/// `compressionStart(format, decompress) -> id`
fn compression_start(
    scope: &mut v8::PinScope,
    args: v8::FunctionCallbackArguments,
    mut rv: v8::ReturnValue,
) {
    // A name: a string of at most 1 KiB; a view where the format belongs is
    // refused, never turned into a string of its numbers.
    let Some(format) = crate::v8_helpers::name_arg(scope, &args, 0) else {
        return;
    };

    let decompress = args.get(1).boolean_value(scope);

    // The namespace is reachable from guest code, so the format is checked here
    // and not only in the constructor that the standard makes throw. No codec
    // is opened: the first chunk written to the stream opens it.
    if Codec::new(&format, decompress).is_none() {
        throw_type_error(
            scope,
            &format!("Unsupported compression format: '{}'", format),
        );
        return;
    }

    let state = state(scope);

    // The table holds the streams the code made until their codecs are opened
    // and released; it has a bound of its own.
    if state.streams.borrow().len() >= MAX_STREAMS {
        throw_type_error(
            scope,
            "at most 1024 compression streams may be made for one request",
        );
        return;
    }

    let id = {
        let mut next = state.next_id.borrow_mut();

        // A u32 that has wrapped would hand out an id another stream still
        // uses: the table's bound (1024) makes that impossible in practice, and
        // the overflow is refused rather than panicking in a debug build.
        let Some(id) = next.checked_add(1) else {
            drop(next);
            throw_type_error(
                scope,
                "this request has made all the compression streams it can",
            );
            return;
        };
        *next = id;
        id
    };

    state.streams.borrow_mut().insert(
        id,
        Stream {
            format,
            decompress,
            codec: None,
        },
    );
    rv.set_uint32(id);
}

/// `compressionPush(id, bytes) -> bytes`
fn compression_push(
    scope: &mut v8::PinScope,
    args: v8::FunctionCallbackArguments,
    mut rv: v8::ReturnValue,
) {
    let Some(id) = stream_id(scope, args.get(0)) else {
        return;
    };

    let bytes = match bytes_of(scope, args.get(1)) {
        Ok(bytes) => bytes,
        Err(crate::v8_helpers::CopyRefusal::NotBytes(_)) => {
            throw_type_error(scope, "a compression stream takes a BufferSource");
            return;
        }
        // The copy bound refused it: its RangeError is the answer.
        Err(crate::v8_helpers::CopyRefusal::Threw) => return,
    };

    let state = state(scope);

    // The first chunk opens the codec, and that is when it takes a place: at
    // most 16 open for one request (blackbox/CONTRACT.md, "Bounds decided
    // before the allocation"); one ended, errored or cancelled gives its place
    // back. The 17th write rejects and fails its stream.
    if !state.streams.borrow().contains_key(&id) {
        throw_type_error(scope, "the compression stream is already closed");
        return;
    }

    if state
        .streams
        .borrow()
        .get(&id)
        .is_some_and(|stream| stream.codec.is_none())
        && state.open() >= MAX_CODECS
    {
        throw_type_error(
            scope,
            "at most 16 compression streams may be open at once for one request",
        );
        return;
    }

    let mut streams = state.streams.borrow_mut();
    let Some(stream) = streams.get_mut(&id) else {
        return;
    };

    if stream.codec.is_none() {
        let Some(codec) = Codec::new(&stream.format, stream.decompress) else {
            throw_type_error(scope, "the compression stream's format is not supported");
            return;
        };
        stream.codec = Some(codec);
    }

    let Some(codec) = stream.codec.as_mut() else {
        return;
    };

    match codec.push(&bytes) {
        Ok(out) => {
            drop(streams);
            let Some(array) = as_uint8array(scope, out) else {
                return;
            };
            rv.set(array.into());
        }
        Err(err) => {
            drop(streams);
            // The codec is done for, and the stream with it: its entry goes,
            // so a later write is "already closed" and the table is not held.
            state.streams.borrow_mut().remove(&id);
            throw_type_error(scope, &format!("compression failed: {}", err));
        }
    }
}

/// `compressionFinish(id) -> bytes`, which also releases the codec.
fn compression_finish(
    scope: &mut v8::PinScope,
    args: v8::FunctionCallbackArguments,
    mut rv: v8::ReturnValue,
) {
    let Some(id) = stream_id(scope, args.get(0)) else {
        return;
    };
    let stream = state(scope).streams.borrow_mut().remove(&id);

    let Some(stream) = stream else {
        throw_type_error(scope, "the compression stream is already closed");
        return;
    };

    // A stream nothing was written to still ends as an empty one does (a gzip
    // stream has its header and footer): its codec is opened here and released
    // in the same call, so it holds no place.
    let codec = match stream.codec {
        Some(codec) => codec,
        None => match Codec::new(&stream.format, stream.decompress) {
            Some(codec) => codec,
            None => {
                throw_type_error(scope, "the compression stream's format is not supported");
                return;
            }
        },
    };

    match codec.finish() {
        Ok(out) => {
            let Some(array) = as_uint8array(scope, out) else {
                return;
            };
            rv.set(array.into());
        }
        Err(err) => throw_type_error(scope, &format!("compression failed: {}", err)),
    }
}

/// `compressionDrop(id)`, for a stream nobody will finish.
fn compression_drop(
    scope: &mut v8::PinScope,
    args: v8::FunctionCallbackArguments,
    _rv: v8::ReturnValue,
) {
    let Some(id) = stream_id(scope, args.get(0)) else {
        return;
    };
    state(scope).streams.borrow_mut().remove(&id);
}

/// Register the ops the compression streams call.
pub fn setup_compression_natives(scope: &mut v8::PinScope) {
    let start = v8::Function::new(scope, compression_start).unwrap();
    super::native::register_op(scope, "compressionStart", start.into());

    let push = v8::Function::new(scope, compression_push).unwrap();
    super::native::register_op(scope, "compressionPush", push.into());

    let finish = v8::Function::new(scope, compression_finish).unwrap();
    super::native::register_op(scope, "compressionFinish", finish.into());

    let release = v8::Function::new(scope, compression_drop).unwrap();
    super::native::register_op(scope, "compressionDrop", release.into());
}
