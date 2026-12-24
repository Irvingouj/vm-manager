// The platform's glue, run in every fresh context before the Application's
// code. It is joined into one line before the Application's first line, so
// the Application's line numbers stay right: every statement ends with a
// semicolon, and comments stand on lines of their own.
//
// What it does:
// - captures, before Application code can replace them, every built-in it
//   uses later;
// - once the Application has loaded (install, called by the epilogue),
//   takes the handler the Application registered as globalThis.default and
//   puts the platform's own handler there, so the runtime calls the
//   platform's handler;
// - for each request, asks the host once whose request it is (binding
//   __vm_platform, operation begin; read by the host from the request in
//   flight), then calls the Application's fetch(request, ctx) with a frozen
//   ctx whose user() answers that User, until the request is over;
// - reports a throw to the host (operation uncaught). HTTP includes the
//   reason for the log. A Job sends only the failure signal;
// - hands Storage bodies across the raw interface as streams (CONTRACT.md,
//   "Storage"; ADR 0019, "Bodies: a handle and a stream"): a put's `body`
//   that JSON cannot carry becomes a marker naming a stream the host can
//   read (one the host itself feeds by its id, or one the glue pumps the
//   code's own stream or bytes into, locked from the call on), and a get's
//   answer names the stream the host feeds, which the glue turns into the
//   ReadableStream the code reads;
// - makes `fetch` the platform's own (CONTRACT.md, "Outbound calls"): it
//   hands the host the call (binding __vm_fetch) and turns the host's answer
//   into the Response, or the rejection (`refused` or `failure`), the code
//   sees; a body goes as a put's does.
//
// The identity is the host's: nothing here decides who is asking. A
// hostile Application that breaks this glue fools only itself.
const __vm_platform_glue_5c1e = (function (global) {
  'use strict';
  const nativeInvoke = global.__nativeBindingInvoke;
  const freeze = Object.freeze;
  const defineProperty = Object.defineProperty;
  const apply = Reflect.apply;
  const PromiseCtor = Promise;
  const promiseThen = Promise.prototype.then;
  const promiseResolve = Promise.resolve;
  const ErrorCtor = Error;
  const TypeErrorCtor = TypeError;
  const StringCtor = String;
  const ResponseCtor = Response;
  const parseJobPayload = JSON.parse;
  const PLATFORM = '__vm_platform';
  const noop = function () {};
  let handler = null;
  let installed = false;
  let user = null;
  let job = null;
  let outstanding = 0;
  let over = false;
  const later = function (callback) {
    apply(promiseThen, apply(promiseResolve, PromiseCtor, []), [callback]);
  };
  // An error's text is handed to the host with no more than the 16,384
  // bytes of an `uncaught` record and a character (CONTRACT.md, "Limits per
  // request": an error of 16 MiB has its record, cut): 16,385 UTF-16 units
  // are at least 16,385 bytes, so a text past the bound still reads past
  // it, and the host cuts it and says so. Without it a text past the 8 MiB
  // of a call's arguments reached the host as nothing.
  const UNCAUGHT_UNITS = 16385;
  const stringSlice = String.prototype.slice;
  const bounded = function (text) {
    return text.length > UNCAUGHT_UNITS ? apply(stringSlice, text, [0, UNCAUGHT_UNITS]) : text;
  };
  const describe = function (error) {
    try {
      if (error !== null && typeof error === 'object') {
        const stack = error.stack;
        if (typeof stack === 'string' && stack.length > 0) {
          return bounded(stack);
        }
      }
      return bounded(StringCtor(error));
    } catch (e) {
      return 'a thrown value that cannot be shown';
    }
  };
  const report = function (error) {
    nativeInvoke(PLATFORM, 'uncaught', { error: describe(error) }, noop, noop);
  };
  const settled = function () {
    outstanding -= 1;
    if (outstanding <= 0) {
      over = true;
    }
  };
  const track = function (promise) {
    outstanding += 1;
    apply(promiseThen, apply(promiseResolve, PromiseCtor, [promise]), [settled, settled]);
  };
  const currentUser = function () {
    if (over || user === null) {
      throw new ErrorCtor('no request in flight: ctx.user() was called after its request was over');
    }
    return user;
  };
  const failure = function () {
    return new ResponseCtor('', { status: 500 });
  };
  // The runtime requires a response even after the host marked a Job
  // failed. Rejecting here would log the rejection in the runtime.
  const jobAnswer = function () {
    return new ResponseCtor(null, { status: 204 });
  };
  // A response whose body is a stream the code still holds a reader on is
  // not one it can give back (CONTRACT.md, "Any other response body": as
  // `new Response` of a locked stream throws in a browser). The lock is
  // read through the getter captured here, before Application code runs, so
  // a guest that redefines `locked` on its stream or on
  // `ReadableStream.prototype`, or that replaces the stream's prototype,
  // does not change the answer. A stream of the guest's own or the request's
  // body is recognised by `instanceof` or by the native id it carries.
  const StreamCtor = global.ReadableStream;
  // The stream's own `cancel`, captured before Application code runs: what
  // ends a stream given to a put that was answered before its body was read
  // (see `release`). The stream's `cancel` property is no use for that, since
  // `claimStream` replaces it with a refusal, and a reader's `cancel` goes
  // through that property.
  const streamCancel = (function () {
    try {
      return StreamCtor === undefined ? null : StreamCtor.prototype.cancel;
    } catch (e) {
      return null;
    }
  })();
  // The default reader's own `releaseLock`, captured for the same reason: a
  // stream handed back (see `release`) is given back with no reader on it.
  const ReaderCtor = global.ReadableStreamDefaultReader;
  const readerRelease = (function () {
    try {
      return ReaderCtor === undefined ? null : ReaderCtor.prototype.releaseLock;
    } catch (e) {
      return null;
    }
  })();
  // The stream's own `getReader`, captured before Application code runs: what
  // takes the lock of a stream given to a refused call back for the call
  // (see `releaseKeepingLock`).
  const streamGetReader = (function () {
    try {
      return StreamCtor === undefined ? null : StreamCtor.prototype.getReader;
    } catch (e) {
      return null;
    }
  })();
  const lockedGetter = (function () {
    try {
      const descriptor =
        StreamCtor === undefined ? null : Object.getOwnPropertyDescriptor(StreamCtor.prototype, 'locked');
      return descriptor !== null && typeof descriptor.get === 'function' ? descriptor.get : null;
    } catch (e) {
      return null;
    }
  })();
  const holdsReaderOn = function (response) {
    let body;
    try {
      body = response.body;
    } catch (e) {
      return false;
    }
    if (body === null || typeof body !== 'object' || lockedGetter === null) {
      return false;
    }
    let isStream = false;
    try {
      isStream = (StreamCtor !== undefined && body instanceof StreamCtor) || typeof body._nativeStreamId === 'number';
    } catch (e) {
      isStream = false;
    }
    if (!isStream) {
      return false;
    }
    try {
      return apply(lockedGetter, body, []) === true;
    } catch (e) {
      return false;
    }
  };
  // Storage bodies across the raw interface (CONTRACT.md, "Storage"; ADR
  // 0019, "Bodies: a handle and a stream"). What the arguments cannot
  // carry as JSON — a stream, an ArrayBuffer, a view of one — the glue
  // hands the host as a marker naming a stream it can read; a get's
  // answer names the stream the host feeds, which the glue turns into the
  // ReadableStream the code reads. Nothing here decides who is allowed or
  // what a key may be: every call reaches the host, which decides and
  // logs it. A stream given to a put is the put's from the call on: the
  // pump takes its reader, which locks it, and its `cancel` is refused
  // (see `claimStream`), so the code can neither read it nor cancel it.
  const CHUNK = 65536;
  const nativeCreateStream = global.__createNativeStream;
  const nativeResponseCreate = global.__responseStreamCreate;
  const nativeResponseWrite = global.__responseStreamWrite;
  const nativeResponseEnd = global.__responseStreamEnd;
  const nativeResponseError = global.__responseStreamError;
  const nativeResponseIsClosed = global.__responseStreamIsClosed;
  const nativeScheduleWritable = global.__nativeScheduleWritable;
  const nativeStreamCancel = global.__nativeStreamCancel;
  const TextEncoderCtor = global.TextEncoder;
  // A chunk of a stream given to a put: its bytes (a `Uint8Array`, any
  // other view of one, an `ArrayBuffer`) or a string, written as UTF-8.
  // `null` for anything else, which fails the put as an errored stream
  // does — a chunk is never left out of a file that then lands as if whole
  // (CONTRACT.md, "Storage: Through the SDK").
  const viewBytes = function (value) {
    if (value instanceof Uint8Array) return value;
    if (value instanceof ArrayBuffer) return new Uint8Array(value);
    if (ArrayBuffer.isView(value)) return new Uint8Array(value.buffer, value.byteOffset, value.byteLength);
    if (typeof value === 'string') return new TextEncoderCtor().encode(value);
    return null;
  };
  // Waits for room in the stream the glue writes to, as the runtime's own
  // response pump waits (its `__nativeScheduleWritable`).
  const writable = function (id) {
    return new PromiseCtor(function (resolve) {
      const timer = globalThis.__nextTimerId++;
      globalThis.__timerCallbacks.set(timer, resolve);
      nativeScheduleWritable(timer, id);
    });
  };
  // Writes `bytes` to the stream `id` in pieces of at most 64 KiB,
  // waiting for room between them: an empty chunk writes nothing, and the
  // file has the same bytes however large the chunks the code made.
  //
  // `gate.over` says that the put it belongs to was answered (see
  // `release`): a pump that finds it set stops at once and writes nothing
  // more. A native that throws because the stream is gone ends the write
  // as a closed stream does.
  const writePieces = async function (id, bytes, gate) {
    try {
      for (let at = 0; at < bytes.length; at += CHUNK) {
        const piece = bytes.subarray(at, Math.min(at + CHUNK, bytes.length));
        for (;;) {
          if (gate.over) return false;
          if (nativeResponseWrite(id, piece)) break;
          if (nativeResponseIsClosed(id)) return false;
          await writable(id);
        }
      }
      return !gate.over;
    } catch (e) {
      return false;
    }
  };
  // Runs `step` and drops whatever it throws or rejects with: for the
  // pumps, which nobody awaits, so that none of them can end unhandled.
  const quietly = async function (step) {
    try {
      await step();
    } catch (e) {
      // Nothing to tell: the put's own answer is what the code sees.
    }
  };
  const pumpBytes = function (id, bytes, gate) {
    return quietly(async function () {
      if (await writePieces(id, bytes, gate)) nativeResponseEnd(id);
    });
  };
  // The JSON text a string would add to a call's arguments, walked
  // without building it: each character's own UTF-8, or the escape that
  // carries it — `"` and `\` doubled, the short escapes of the controls
  // JSON writes short, every other control as `\uXXXX`, and a lone
  // surrogate the same (a well-formed stringify escapes it); a surrogate
  // pair is its one character of 4 bytes. Whether all of it is at most
  // `bytes`, not counting the quotes ("between its quotes"); the walk
  // stops as soon as it is not.
  const jsonAtMost = function (text, bytes) {
    let size = 0;
    const length = text.length;
    for (let i = 0; i < length; i++) {
      const code = text.charCodeAt(i);
      if (code === 0x22 || code === 0x5c || code === 0x08 || code === 0x09 || code === 0x0a || code === 0x0c || code === 0x0d) {
        size += 2;
      } else if (code < 0x20) {
        size += 6;
      } else if (code < 0x80) {
        size += 1;
      } else if (code < 0x800) {
        size += 2;
      } else if (code >= 0xd800 && code <= 0xdbff) {
        const next = i + 1 < length ? text.charCodeAt(i + 1) : 0;
        if (next >= 0xdc00 && next <= 0xdfff) {
          size += 4;
          i += 1;
        } else {
          size += 6;
        }
      } else if (code >= 0xdc00 && code <= 0xdfff) {
        size += 6;
      } else {
        size += 3;
      }
      if (size > bytes) return false;
    }
    return true;
  };
  // A string's UTF-8 written to the stream `id` in pieces of at most
  // 64 KiB, one piece encoded at a time, so the whole encoding is never
  // built (the string may be 20 MiB and the context has 64 MiB). A piece
  // never splits a surrogate pair — it is one code point of 4 bytes — and
  // a lone surrogate is encoded as U+FFFD, as TextEncoder does and as the
  // raw interface's own path of a short string does.
  const writeStringPieces = async function (id, text, gate) {
    const encoder = new TextEncoderCtor();
    const length = text.length;
    let at = 0;
    while (at < length) {
      // The largest slice from `at` whose UTF-8 is at most 64 KiB.
      let size = 0;
      let end = at;
      while (end < length) {
        const code = text.charCodeAt(end);
        let step = 1;
        let add;
        if (code < 0x80) {
          add = 1;
        } else if (code < 0x800) {
          add = 2;
        } else if (code >= 0xd800 && code <= 0xdbff) {
          const next = end + 1 < length ? text.charCodeAt(end + 1) : 0;
          if (next >= 0xdc00 && next <= 0xdfff) {
            add = 4;
            step = 2;
          } else {
            add = 3;
          }
        } else {
          add = 3;
        }
        if (size + add > CHUNK) break;
        size += add;
        end += step;
      }
      // One code point never passes the bound, so a piece is always made.
      if (!(await writePieces(id, encoder.encode(text.substring(at, end)), gate))) return false;
      at = end;
    }
    return true;
  };
  const pumpString = function (id, text, gate) {
    return quietly(async function () {
      if (await writeStringPieces(id, text, gate)) nativeResponseEnd(id);
    });
  };
  const pumpStream = function (id, stream, gate) {
    return quietly(function () {
      return pumpStreamTo(id, stream, gate);
    });
  };
  const pumpStreamTo = async function (id, stream, gate) {
    let failed = null;
    try {
      const reader = stream.getReader();
      gate.reader = reader;
      for (;;) {
        if (gate.over) return;
        const read = await reader.read();
        if (gate.over) return;
        if (read.done) break;
        const bytes = viewBytes(read.value);
        if (bytes === null) {
          // Not bytes and not a string: the put fails `body-failed`, as a
          // stream that errors does, and nothing lands.
          throw new TypeErrorCtor('a chunk of a stream given to a put must be a Uint8Array, an ArrayBuffer, a view of one, or a string');
        }
        if (bytes.length === 0) continue;
        if (!(await writePieces(id, bytes, gate))) return;
      }
    } catch (error) {
      failed = error;
    }
    // A stream that failed ends the put as `body-failed`, never as if it
    // had ended cleanly. A put already answered has no use for either.
    if (gate.over) return;
    if (failed !== null) nativeResponseError(id, describe(failed));
    else nativeResponseEnd(id);
  };
  // Whether a stream can still be read: one locked (another reader holds
  // it) or already read to its end cannot be. The state is read through
  // the guest's own implementation marker, as the locked getter above is.
  const streamState = function (stream) {
    if (stream.locked === true) return 'locked';
    const state = stream._state;
    return (state === 'closed' || state === 'errored') ? 'ended' : 'readable';
  };
  // What the glue hands the host in place of a put's `body`, or the body
  // itself when JSON can carry it, or nothing when it can carry the
  // refusal too (a number, a boolean, a Blob: the host answers
  // `malformed`). A string whose JSON would pass 64 KiB is a body like
  // bytes are (CONTRACT.md, "A host call's arguments are bounded"):
  // pumped into a stream of the code's own, so that whatever the body,
  // the glue hands the host at most 64 KiB for it — a short string may
  // travel with the arguments.
  const putBody = function (body, gate) {
    if (typeof body === 'string') {
      if (jsonAtMost(body, CHUNK)) return body;
      let id;
      try {
        id = nativeResponseCreate();
      } catch (e) {
        // The code may not have another stream of its own (the bound is
        // 16 a request): the host answers `unavailable` in its place in
        // the order.
        return { $busy: true };
      }
      gate.id = id;
      pumpString(id, body, gate);
      return { $pumped: id };
    }
    if (body === null) return body;
    if (body !== null && typeof body === 'object') {
      if (typeof body._nativeStreamId === 'number') {
        // The stream is the put's from the call on: like a body given to
        // fetch, it cannot be cancelled any more (`cancel()` rejects with
        // a TypeError), and the put goes on.
        claimStream(body);
        return { $native: body._nativeStreamId };
      }
      if (StreamCtor !== undefined && body instanceof StreamCtor) {
        const state = streamState(body);
        if (state === 'locked') return { $locked: true };
        if (state === 'ended') return { $closed: true };
        let id;
        try {
          id = nativeResponseCreate();
        } catch (e) {
          // The code may not have another stream of its own (the bound is
          // 16 a request): the host answers `unavailable` in its place in
          // the order.
          return { $busy: true };
        }
        // The pump takes the stream's reader, which locks it, and the
        // stream is the put's from the call on.
        gate.id = id;
        gate.stream = body;
        pumpStream(id, body, gate);
        claimStream(body);
        return { $pumped: id };
      }
      if (body instanceof ArrayBuffer || ArrayBuffer.isView(body)) {
        const bytes = body instanceof ArrayBuffer ? new Uint8Array(body) : new Uint8Array(body.buffer, body.byteOffset, body.byteLength);
        let id;
        try {
          id = nativeResponseCreate();
        } catch (e) {
          return { $busy: true };
        }
        gate.id = id;
        pumpBytes(id, bytes, gate);
        return { $pumped: id, $length: bytes.length };
      }
    }
    return undefined;
  };
  // A stream a put has taken: the code can neither read it (the pump's
  // reader holds it) nor cancel it. A browser's Streams refuses `cancel()`
  // of a locked stream with a TypeError; the surface here does not, so the
  // platform's glue refuses it: the stream belongs to the host until the
  // put has ended.
  const claimStream = function (stream) {
    defineProperty(stream, 'cancel', {
      value: function () {
        return PromiseCtor.reject(new TypeErrorCtor('the stream was given to a put: it is locked, and the put goes on'));
      },
      writable: false,
      enumerable: false,
      configurable: false,
    });
  };
  // A get's answer names the stream the host feeds: turned into the
  // ReadableStream it is before the code sees the answer.
  const answered = function (command, resolve) {
    return function (answer) {
      if (command === 'storage.get' && answer !== null && typeof answer === 'object') {
        const ok = answer.ok;
        if (ok !== null && typeof ok === 'object' && ok.body !== null && typeof ok.body === 'object' && typeof ok.body.$stream === 'number') {
          ok.body = nativeCreateStream(ok.body.$stream);
        }
      }
      resolve(answer);
    };
  };
  // A put is answered: the stream of the code's own the glue made for its
  // body stops counting against the request's 16, whatever the answer was
  // and whether or not the host ever took the stream (a refusal, a
  // `malformed`, a `limit` or an `unavailable` decided before the body was
  // read leave it with no reader). The pump stops, the code's own stream
  // (if the body was one) is cancelled — its source's `cancel` is called,
  // and a read the pump was waiting on is settled — and the runtime closes
  // the stream towards the host: a pump waiting for room is woken and finds
  // it closed. A put the host took is over when it is answered, so nothing
  // it read is cut; cancelling a stream that already ended does nothing.
  //
  // `handedBack` says the host never took the body: it answered the call
  // before the body was asked for (a call refused or found malformed with no
  // work done, `$returned` in the answer). The stream is then given back as a
  // call that was never made leaves it: cancelled, and with no reader on it,
  // even when the pump had read what it could in the meantime. A call the
  // host took the body of (or one it decided after its own work) leaves the
  // stream the pump holds locked, as before.
  const release = function (gate, handedBack) {
    if (gate.over) return;
    gate.over = true;
    const id = gate.id;
    const stream = gate.stream;
    if (stream !== null && typeof streamCancel === 'function') {
      quietly(function () {
        return apply(streamCancel, stream, []);
      });
    }
    if (handedBack === true && gate.reader !== null && typeof readerRelease === 'function') {
      try {
        apply(readerRelease, gate.reader, []);
      } catch (e) {
        // A reader with a read still pending cannot be released: the cancel
        // above settles the reads, so it is the stream's own business.
      }
    }
    if (id !== null) {
      quietly(function () {
        nativeStreamCancel(id);
      });
    }
  };
  // Whether the host says it never took the body of the call it answers
  // (`$returned`): the host's mark, taken off before the code sees the answer.
  const takeReturned = function (answer) {
    if (answer !== null && typeof answer === 'object' && answer.$returned === true) {
      delete answer.$returned;
      return true;
    }
    return false;
  };
  // A call refused that kept its body (the host's answer says so: no
  // `$returned`; CONTRACT.md, "A stream given to a call that is refused is the
  // call's all the same"): released as above, and the code's own stream stays
  // the call's, locked, whatever its size. The runtime's `cancel` lets the
  // lock go when the stream had not ended (the pump's reader is dropped from
  // it, so a stream the pump had not read to its end came back unlocked, one
  // that it had came back locked), so the lock is taken again here, at once, by a reader the
  // glue holds and never reads with. What the cancel did stands: the
  // source's `cancel` was called and it is pulled no more, the stream's own
  // queue is dropped, the pump's waiting read is settled, and the stream
  // towards the host is closed, which drops the chunks the pump had written
  // to it and wakes a pump waiting for room, which then stops.
  const releaseKeepingLock = function (gate) {
    const stream = gate.stream;
    release(gate, false);
    if (stream === null || streamGetReader === null || lockedGetter === null) return;
    try {
      if (apply(lockedGetter, stream, []) !== true) apply(streamGetReader, stream, []);
    } catch (e) {
      // A stream that cannot be read from any more is held all the same.
    }
  };
  const invokeThrough = function (binding, command, args, resolve, reject) {
    const gate = { over: false, id: null, stream: null, reader: null };
    // Whatever the call, the host's mark is taken off before the code sees
    // the answer.
    let given = function (answer) {
      takeReturned(answer);
      return resolve(answer);
    };
    let failed = reject;
    if (command === 'storage.put' && args !== null && typeof args === 'object' && !Array.isArray(args)) {
      const body = args.body;
      if (body !== undefined) {
        const marked = putBody(body, gate);
        if (marked !== undefined) args.body = marked;
      }
      given = function (answer) {
        release(gate, takeReturned(answer));
        return resolve(answer);
      };
      failed = function (error) {
        release(gate);
        return reject(error);
      };
    }
    try {
      nativeInvoke(binding, command, args, answered(command, given), failed);
    } catch (error) {
      release(gate);
      throw error;
    }
  };
  defineProperty(global, '__nativeBindingInvoke', { value: invokeThrough, writable: true, enumerable: false, configurable: true });
  // Outbound calls (CONTRACT.md, "Outbound calls"): `fetch` is the
  // platform's. The glue reads what the code gave, hands the host the
  // address, the method, the headers and the body (a string within 64 KiB
  // goes with the arguments; every other body is a stream the host reads,
  // as a put's is), and turns the host's answer into the `Response` or the
  // rejection the code sees. Nothing here decides who may call what: every
  // call reaches the host, which decides and logs it.
  const FETCH = '__vm_fetch';
  const nativeNormalize = global.__normalizeFetchInput;
  const nativeEncodeBody = global.__encodeFetchBody;
  const RequestCtor = global.Request;
  const URLSearchParamsCtor = global.URLSearchParams;
  const FormDataCtor = global.FormData;
  const BlobCtor = global.Blob;
  const arrayIsArray = Array.isArray;
  const objectKeys = Object.keys;
  // The bytes of a string as UTF-8 (a lone surrogate is U+FFFD, three).
  const utf8Length = function (text) {
    let size = 0;
    const length = text.length;
    for (let i = 0; i < length; i++) {
      const code = text.charCodeAt(i);
      if (code < 0x80) {
        size += 1;
      } else if (code < 0x800) {
        size += 2;
      } else if (code >= 0xd800 && code <= 0xdbff) {
        const next = i + 1 < length ? text.charCodeAt(i + 1) : 0;
        if (next >= 0xdc00 && next <= 0xdfff) {
          size += 4;
          i += 1;
        } else {
          size += 3;
        }
      } else {
        size += 3;
      }
    }
    return size;
  };
  // The headers the code gave as the host takes them: a list of
  // [name, value] strings.
  const headerPairs = function (headers) {
    const pairs = [];
    if (headers === null || headers === undefined) return pairs;
    if (arrayIsArray(headers)) {
      for (let i = 0; i < headers.length; i++) {
        const pair = headers[i];
        pairs.push([StringCtor(pair[0]), StringCtor(pair[1])]);
      }
    } else if (typeof headers === 'object') {
      const names = objectKeys(headers);
      for (let i = 0; i < names.length; i++) {
        pairs.push([names[i], StringCtor(headers[names[i]])]);
      }
    }
    return pairs;
  };
  const refusedError = function (refused) {
    let reason = 'refused';
    try {
      reason = refused.refusal.reason;
    } catch (e) {
      // The reason is what the host said, whatever shape it came in.
    }
    const error = new ErrorCtor('fetch refused: ' + reason);
    error.refused = refused;
    return error;
  };
  const failedError = function (failed) {
    let kind = 'failed';
    try {
      kind = failed.kind;
    } catch (e) {
      // The kind is what the host said, whatever shape it came in.
    }
    const error = new ErrorCtor('fetch failed: ' + kind);
    error.failure = failed;
    return error;
  };
  // The `Response` an allowed call resolves with: the body is the stream
  // the host feeds (none for a status or a method that has none).
  const responseOf = function (ok) {
    const body = ok.body !== null && typeof ok.body === 'object' && typeof ok.body.$stream === 'number' ? nativeCreateStream(ok.body.$stream) : null;
    const response = new ResponseCtor(body, { status: ok.status, statusText: ok.statusText, headers: ok.headers });
    defineProperty(response, 'url', { value: ok.url, writable: false, enumerable: true, configurable: true });
    defineProperty(response, 'redirected', { value: ok.redirected === true, writable: false, enumerable: true, configurable: true });
    return response;
  };
  const fetchBody = function (body, gate) {
    const marked = putBody(body, gate);
    if (typeof body === 'string' && marked !== null && typeof marked === 'object' && typeof marked.$pumped === 'number') {
      marked.$length = utf8Length(body);
    }
    return marked;
  };
  // A call made with these arguments: answered by the host, once.
  const fetchCall = function (spec, resolve, reject, binding) {
    const gate = { over: false, id: null, stream: null, reader: null };
    const args = { url: spec.url, method: spec.method, headers: spec.headers };
    if (binding !== undefined) args.secret = binding;
    if (spec.redirect !== undefined) args.redirect = spec.redirect;
    if (spec.body !== undefined && spec.body !== null) {
      const marked = fetchBody(spec.body, gate);
      if (marked === undefined) {
        reject(new TypeErrorCtor('fetch: the body is none of a string, bytes, a stream, URLSearchParams, FormData or a Blob'));
        return;
      }
      if (marked !== null && typeof marked === 'object' && (marked.$locked === true || marked.$closed === true)) {
        reject(new TypeErrorCtor('fetch: the body is a stream that was read or is locked'));
        return;
      }
      args.body = marked;
    }
    const answered = function (answer) {
      const returned = takeReturned(answer);
      if (answer !== null && typeof answer === 'object' && answer.ok !== null && typeof answer.ok === 'object') {
        let response;
        try {
          response = responseOf(answer.ok);
        } catch (e) {
          release(gate, false);
          reject(failedError({ kind: 'unreachable', why: 'protocol' }));
          return;
        }
        resolve(response);
        return;
      }
      if (answer !== null && typeof answer === 'object' && answer.refused !== undefined && answer.refused !== null) {
        // What the call did with the body is the host's word, not the
        // refusal's reason: one refused with no work done (`not-https` at
        // the call, no address) handed it back, every other kept it.
        if (returned) release(gate, true);
        else releaseKeepingLock(gate);
        reject(refusedError(answer.refused));
        return;
      }
      release(gate, returned);
      if (answer !== null && typeof answer === 'object' && answer.error !== undefined && answer.error !== null) {
        reject(failedError(answer.error));
      } else {
        reject(new ErrorCtor('fetch: the platform gave no answer'));
      }
    };
    try {
      nativeInvoke(FETCH, 'fetch', args, answered, function (error) {
        release(gate);
        reject(error);
      });
    } catch (error) {
      release(gate);
      reject(error);
    }
  };
  const fetchThrough = function (input, init, binding) {
    return new PromiseCtor(function (resolve, reject) {
      let spec;
      try {
        const options = init === undefined || init === null ? {} : init;
        const normalized = nativeNormalize(input, options);
        let redirect = options.redirect;
        if (redirect === undefined && RequestCtor !== undefined && input instanceof RequestCtor) redirect = input.redirect;
        let body = normalized.body;
        if (body !== null && body !== undefined && typeof body !== 'object' && typeof body !== 'string') body = StringCtor(body);
        spec = {
          url: StringCtor(normalized.url),
          method: StringCtor(normalized.method),
          headers: headerPairs(normalized.headers),
          redirect: redirect === undefined || redirect === null ? undefined : StringCtor(redirect),
          body: body,
        };
      } catch (error) {
        reject(error);
        return;
      }
      const body = spec.body;
      const encoded =
        body !== null &&
        typeof body === 'object' &&
        ((URLSearchParamsCtor !== undefined && body instanceof URLSearchParamsCtor) ||
          (FormDataCtor !== undefined && body instanceof FormDataCtor) ||
          (BlobCtor !== undefined && body instanceof BlobCtor));
      if (!encoded) {
        fetchCall(spec, resolve, reject, binding);
        return;
      }
      // Bodies the runtime knows how to write as bytes, and the content
      // type they imply when the code set none.
      const given = {};
      const names = spec.headers;
      for (let i = 0; i < names.length; i++) given[names[i][0]] = names[i][1];
      apply(promiseThen, apply(promiseResolve, PromiseCtor, [nativeEncodeBody(body, given)]), [
        function (bytes) {
          const type = given['Content-Type'];
          let has = false;
          for (let i = 0; i < names.length; i++) {
            if (names[i][0].toLowerCase() === 'content-type') has = true;
          }
          if (!has && typeof type === 'string') names.push(['content-type', type]);
          if (!has && typeof type !== 'string' && BlobCtor !== undefined && body instanceof BlobCtor && typeof body.type === 'string' && body.type !== '') names.push(['content-type', body.type]);
          spec.body = bytes;
          fetchCall(spec, resolve, reject, binding);
        },
        reject,
      ]);
    });
  };
  // Only the separate operation on the context opts in. No member of
  // RequestInit, forwarded header, or extra argument to fetch does.
  const plainFetch = function (input, init) {
    return fetchThrough(input, init);
  };
  defineProperty(global, 'fetch', { value: plainFetch, writable: true, enumerable: false, configurable: true });
  const serve = function (request, runtimeContext) {
    return new PromiseCtor(function (resolve) {
      const fail = function (error) {
        if (job !== null) {
          // Never inspect a Job's thrown value. Even reading its stack
          // could run guest code or expose the entire private payload.
          nativeInvoke(PLATFORM, 'uncaught', null, noop, noop);
          resolve(jobAnswer());
        } else {
          report(error);
          resolve(failure());
        }
      };
      const start = function () {
        let runtimeWaitUntil = null;
        try {
          if (runtimeContext !== null && typeof runtimeContext === 'object' && typeof runtimeContext.waitUntil === 'function') {
            runtimeWaitUntil = runtimeContext.waitUntil;
          }
        } catch (e) {
          runtimeWaitUntil = null;
        }
        const ctx = freeze({
          fetchWithSecret: function (name, url, init) {
            if (typeof name !== 'string' || typeof url !== 'string') {
              throw new TypeErrorCtor('a Secret name and an absolute URL must be strings');
            }
            return fetchThrough(url, init, name);
          },
          user: function () {
            return currentUser();
          },
          waitUntil: function (promise) {
            if (!over) {
              track(promise);
            }
            if (runtimeWaitUntil !== null) {
              runtimeWaitUntil(promise);
            }
          },
        });
        outstanding += 1;
        let result;
        try {
          const registered = handler;
          if (job !== null) {
            const event = freeze({ id: job.id, name: job.name, attempt: job.attempt,
              scheduledAt: job.scheduled, payload: parseJobPayload(job.payload_json) });
            result = apply(registered.job, registered, [event, ctx]);
          } else {
            const fetch = lookUp(registered);
            if (typeof fetch === 'string') {
              throw new ErrorCtor(fetch);
            }
            result = apply(fetch, registered, [request, ctx]);
          }
        } catch (error) {
          settled();
          fail(error);
          return;
        }
        apply(promiseThen, apply(promiseResolve, PromiseCtor, [result]), [
          function (response) {
            settled();
            if (job !== null) {
              resolve(jobAnswer());
            } else if (response instanceof ResponseCtor) {
              if (holdsReaderOn(response)) {
                fail(new ErrorCtor('the response body is a ReadableStream the code still holds a reader on: release the reader before giving the body back'));
                return;
              }
              resolve(response);
            } else {
              fail(new ErrorCtor('the fetch handler did not answer with a Response'));
            }
          },
          function (error) {
            settled();
            fail(error);
          },
        ]);
      };
      if (user !== null) {
        start();
        return;
      }
      nativeInvoke(PLATFORM, 'begin', null, function (answer) {
        if (answer === null || typeof answer !== 'object' || answer.ok === null || typeof answer.ok !== 'object') {
          fail(new ErrorCtor('the platform could not say whose request this is'));
          return;
        }
        const given = answer.ok.user;
        job = answer.ok.job;
        freeze(given.groups);
        user = freeze(given);
        later(start);
      }, fail);
    });
  };
  // The handler's fetch function as a request looks for it, or what is
  // wrong when there is none: one lookup for a request and for the load
  // (blackbox/CONTRACT.md, "A Version is made only of a bundle that loads").
  // A getter of fetch runs here, under the limits of whoever looks.
  const lookUp = function (registered) {
    if (registered === null || (typeof registered !== 'object' && typeof registered !== 'function')) {
      return 'the Application registered no handler: assign globalThis.default = { fetch(request, ctx) { ... } }';
    }
    const fetch = registered.fetch;
    if (typeof fetch !== 'function') {
      return 'the Application registered no fetch function: assign globalThis.default = { fetch(request, ctx) { ... } }';
    }
    return fetch;
  };
  const platformHandler = freeze({
    fetch: function (request, env, runtimeContext) {
      return serve(request, runtimeContext);
    },
  });
  const install = function () {
    if (installed) {
      return;
    }
    installed = true;
    handler = global.default;
    defineProperty(global, 'default', { value: platformHandler, writable: false, enumerable: false, configurable: false });
  };
  // The load's own end (the epilogue of a load, glue.rs): the handler is
  // taken as a request takes it and looked for as a request looks for it;
  // none is thrown as the one text the engine reads as no handler.
  const check = function () {
    install();
    if (typeof lookUp(handler) === 'string') {
      throw '__vm_platform_glue_5c1e: no handler';
    }
  };
  return freeze({ install: install, check: check });
})(globalThis);
