// An Application that puts every kind of body the raw interface takes, and
// every kind it refuses (CONTRACT.md, "Storage: Through the raw
// interface"; blackbox/tests/storage_stream_put.rs). A body is a
// ReadableStream, a string (written as UTF-8), an ArrayBuffer or an
// ArrayBufferView; nothing else is taken. The routes make each of them in
// JavaScript, because a test's JSON can only carry hex or text.
//
// Every route answers { answer: <what invoke resolved to, or
// { threw: <message> }> }.
//
// Routes (POST, JSON):
//   /put-string { resource, key, body, content_type }
//   /put-buffer { resource, key, hex, content_type }    an ArrayBuffer
//   /put-view   { resource, key, hex, content_type }    an ArrayBufferView
//   /put-own-stream { resource, key, hexChunks, failAt, cancelAt, stallMs,
//                     content_type }
//       a ReadableStream the code makes, its chunks from `hexChunks`:
//       `failAt`: the stream errors once that many chunks are out;
//       `cancelAt`: the code tries to cancel the stream right after asking
//       the put (the stream is the put's from the call on: locked, the
//       cancel rejects with a TypeError, the put goes on): the answer then
//       holds `locked` and `cancel` ({ cancelThrew, isTypeError });
//       `stallMs`: a pause before each chunk;
//       `sizes`: instead of `hexChunks`, chunks of those lengths in bytes
//       (one byte of `(index + 1) & 0xff` repeated: a chunk may be any
//       size, the platform's glue cuts the larger ones)
//   /put-request-body { resource, key, content_type, read }
//       a put of the request's own body: the request is POSTed with the
//       bytes to write as its body. With read=first, consume a chunk before
//       the put and report its size.
//   /put-locked   { resource, key }   a stream locked by a reader
//   /put-read     { resource, key }   a stream already read to its end
//   /put-none     { resource, key, kind }   number, undefined (no `body`),
//                                     boolean, object, array, blob: none
//                                     of the kinds a put takes; and `null`,
//                                     which is an empty file
//   /own-stream-puts { resource, keyPrefix, count }
//       `count` puts of streams that never yield a byte, none of them
//       awaited, then one more awaited: { seventeenth: <answer> }
//   /own-stream-puts-held { resource, keyPrefix, count, holdMs }
//       `count` puts of streams that never yield a byte, none of them
//       awaited, then the request is held open for `holdMs` and answers
//       { held: true } (blackbox/tests/process_fault_operations.rs: the
//       request is still in flight, its puts being carried out, when its
//       engine process is killed)
//   /own-stream-puts-oom { resource, keyPrefix, count }
//       `count` puts of streams that never yield a byte, none awaited; 300
//       ms later `new Array(2**27).fill(0)`: the engine ends its process
//       (blackbox/tests/process_fault_operations.rs)
//   /pumped-cancel { resource, key, variant, chunks: [a, b, c] }
//       a put whose body is a stream of the platform's own kind made by
//       hand (`__responseStreamCreate()`, `{ $pumped: id }`), two chunks
//       written, then `__nativeStreamCancel(id)`: variant "end" writes the
//       third chunk and ends the stream, then awaits the put: { cancel,
//       steps, answer }; variant "go-on" answers after 500 ms without ending
//       it: { cancel, steps, settledBeforeAnswer }
//       (blackbox/tests/storage_stream_taken.rs)
//   /copy-after-replace { resource, from, to, replaceWith }
//       get `from`, put `replaceWith` at `from` (which leaves the body got
//       before untouched: the file as it was opened), then put that body at
//       `to`: { first, replaced, second }
//   /named-again { resource, key, bFirst, cancel, ownStreams }
//       a body named to a put is one of the request's own: the files `a`
//       and `b` are got (`b` first when `bFirst`, else `a` first), after
//       `ownStreams` puts of small streams of the code's own, each awaited
//       (so that the stream numbers on the two sides may differ); the body
//       of `a` is read to its end (or, with `cancel`, cancelled) and then
//       named to a put at `key`; `b`'s body, held unread meanwhile, is read
//       afterwards: { ownPuts, drained, put, bRead } where a read is
//       { length, as, bs, others } (counts of the bytes `A`, `B` and the
//       rest) or { threw }
//   /put-order { resource, key, mode, text, marker, content_type }
//       one put whose body is `text` (mode "string"), the body of the file
//       `a` read to its end (mode "drained"), or `marker` written by hand
//       (mode "hand"); `content_type` is given as it is when present:
//       { answer }
//   /hand-two-keys?spec={ source, resource, key, variant, read, ref }
//       (the request's own body is the stream when `source` is "request")
//       one put whose body is a marker of two keys written by hand: the
//       stream's number `$native` with `$pumped` (a stream of the code's
//       own: variant "pumped"; the same number: "same") or `$length` (variant
//       "length") or `x` (variant "extra"); `read`: the stream was begun
//       (one chunk read, lock released) first; `ref`: both numbers name
//       nothing. { answer } or { noId } when the stream has no number.
//   /given-twice?spec={ source, resource, keyA, keyB, keyC, read }
//       the body put to `keyA` by the stream itself (after `read` "end", it
//       was read to its end first), then named by its number, by hand, to
//       `keyB`; `keyC` gets `{ $native: 9999 }`: { first, second, nothing }
//   /refused-then?spec={ source, state, refuse, then, resource, second }
//       a stream given the ordinary way to a put that is refused for a
//       reason of its own, then read to its end by the code or given to a
//       valid put: { refusedAnswer, afterwards } or { refusedAnswer,
//       lockedAfter, second }
//   /give-and-read?spec={ source, state, resource, key }
//       a put started and not awaited, the same stream read at once, in the
//       same turn: { call, read: { bytes, chunks, firstByteOfEach, error },
//       begun (the length of the chunk read first), lockedAfter }
//   /hand-markers { resource, count }
//       `b` is got and held unread; then for each n from 0 to `count`,
//       put `hand-native-<n>` with the body `{ $native: n }` and
//       `hand-pumped-<n>` with `{ $pumped: n }`, written by hand; then
//       `b`'s body is read: { puts: [{ key, answer }], bRead }

function unhex(text) {
  const out = new Uint8Array(text.length / 2);
  for (let i = 0; i < out.length; i++) out[i] = parseInt(text.slice(i * 2, i * 2 + 2), 16);
  return out;
}

const message = (e) => String((e && e.message) || e);

async function call(operation, args) {
  try {
    return await env.VM.invoke(operation, args);
  } catch (e) {
    return { threw: message(e) };
  }
}

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

const json = (value, status = 200) =>
  new Response(JSON.stringify(value), {
    status,
    headers: { "content-type": "application/json" },
  });

// The metadata of an answer's `ok`, without its body.
function metadataOf(ok) {
  const c = { ...ok };
  delete c.body;
  return c;
}

function argsFor(b, body) {
  const args = { resource: b.resource, key: b.key, body };
  if (b.content_type !== undefined) args.content_type = b.content_type;
  return args;
}

// A stream the code makes, fed from `hexChunks`, that may fail, stall, or
// be cancelled by the code itself.
function madeStream(b) {
  const chunks = Array.isArray(b.sizes)
    ? b.sizes.map((size, i) => new Uint8Array(Number(size)).fill((i + 1) & 0xff))
    : (b.hexChunks || []).map(unhex);
  const failAt = b.failAt === undefined || b.failAt === null ? -1 : Number(b.failAt);
  const stallMs = Number(b.stallMs || 0);
  let at = 0;
  const stream = new ReadableStream({
    async pull(controller) {
      if (stallMs) await sleep(stallMs);
      if (at === failAt) {
        controller.error(new Error("the stream failed on purpose"));
        return;
      }
      if (at >= chunks.length) {
        controller.close();
        return;
      }
      controller.enqueue(chunks[at]);
      at += 1;
    },
  });
  return stream;
}

// A stream that never yields a byte and never ends: a put of it waits for
// its body until the request ends.
function stalledStream() {
  return new ReadableStream({
    start() {
      return new Promise(() => {});
    },
  });
}

// Reads a stream to its end; what it held, counted by byte: `A`, `B`, other.
async function readAll(stream) {
  try {
    const reader = stream.getReader();
    let length = 0;
    let as = 0;
    let bs = 0;
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      const bytes = value instanceof Uint8Array ? value : new Uint8Array(value);
      for (let i = 0; i < bytes.length; i++) {
        if (bytes[i] === 65) as += 1;
        else if (bytes[i] === 66) bs += 1;
      }
      length += bytes.length;
    }
    return { length, as, bs, others: length - as - bs };
  } catch (e) {
    return { threw: message(e) };
  }
}

const smallStream = () =>
  new ReadableStream({
    start(controller) {
      controller.enqueue(new Uint8Array([1, 2, 3]));
      controller.close();
    },
  });

// The stream the two-key and given-twice routes work on: the stored file `a`'s
// body or the request's own, and the number the host gave it.
async function streamFor(source, resource, request) {
  if (source === "request") return { body: request.body };
  if (source === "own") {
    // 5 chunks of 1,000 bytes of the pattern `index % 251`.
    let sent = 0;
    return {
      body: new ReadableStream({
        pull(controller) {
          if (sent >= 5) {
            controller.close();
            return;
          }
          const chunk = new Uint8Array(1000);
          for (let i = 0; i < 1000; i++) chunk[i] = (sent * 1000 + i) % 251;
          sent += 1;
          controller.enqueue(chunk);
        },
      }),
    };
  }
  const got = await call("storage.get", { resource, key: "a" });
  if (!got || !got.ok) return { error: got };
  return { body: got.ok.body };
}

// Begins to read: one chunk, then the lock is let go.
async function beginRead(body) {
  const reader = body.getReader();
  await reader.read();
  reader.releaseLock();
}

async function readToEnd(body) {
  const reader = body.getReader();
  for (;;) {
    const { done } = await reader.read();
    if (done) break;
  }
  reader.releaseLock();
}


// Reads a stream to its end by a reader, catching what is thrown: what the
// code sees of a stream after a call that was refused.
async function afterwards(stream) {
  const out = { lockedBefore: stream.locked, bytes: 0, firstBytes: "", error: null };
  try {
    const reader = stream.getReader();
    const head = [];
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      for (let i = 0; i < value.length; i++) if (head.length < 16) head.push(value[i]);
      out.bytes += value.length;
    }
    reader.releaseLock();
    out.firstBytes = head.map((b) => b.toString(16).padStart(2, "0")).join("");
  } catch (e) {
    out.error = message(e);
  }
  out.locked = stream.locked;
  return out;
}

// One chunk read through a reader, the lock let go.
async function beginOnce(stream) {
  const reader = stream.getReader();
  await reader.read();
  reader.releaseLock();
}


// Starts reading the stream to its end at once (in the turn it is called):
// each chunk's length and first byte, at most 64 chunks, whatever is thrown.
function readAtOnce(stream, out) {
  return (async () => {
    try {
      const reader = stream.getReader();
      for (let i = 0; i < 64; i++) {
        const { done, value } = await reader.read();
        if (done) break;
        out.bytes += value.length;
        out.chunks += 1;
        out.firstByteOfEach.push(value[0]);
      }
      reader.releaseLock();
    } catch (e) {
      out.error = message(e);
    }
  })();
}

// One chunk read, the lock let go: its length.
async function beginLength(stream) {
  const reader = stream.getReader();
  const { value } = await reader.read();
  reader.releaseLock();
  return value ? value.length : 0;
}

globalThis.default = {
  async fetch(request) {
    const url = new URL(request.url);
    if (url.pathname === "/put-request-body") {
      const target = new URL(request.url);
      const b = {
        resource: target.searchParams.get("resource") || "marketing",
        key: target.searchParams.get("key") || "upload.bin",
        content_type: target.searchParams.get("content_type") || undefined,
      };
      if (target.searchParams.get("read") === "first") {
        const begun = await beginLength(request.body);
        return json({ begun, answer: await call("storage.put", argsFor(b, request.body)) });
      }
      return json({ answer: await call("storage.put", argsFor(b, request.body)) });
    }
    if (url.pathname === "/wait") {
      // GET /wait?ms=: answers after `ms` (blackbox/tests/body_served_across_connection_limit_timing.rs).
      const ms = Number(url.searchParams.get("ms") || "0");
      await sleep(ms);
      return json({ waited: ms });
    }
    if (url.pathname === "/put-request-body-unawaited") {
      // The request's own body given to a put that is not awaited; the
      // request answers after 200 ms (blackbox/tests/body_passed_on_request_ends.rs).
      const target = new URL(request.url);
      const b = {
        resource: target.searchParams.get("resource") || "marketing",
        key: target.searchParams.get("key") || "upload.bin",
      };
      call("storage.put", argsFor(b, request.body));
      await sleep(200);
      return json({ started: true });
    }
    if (url.pathname === "/hand-two-keys" || url.pathname === "/given-twice") {
      const spec = JSON.parse(url.searchParams.get("spec") || "{}");
      const made = await streamFor(spec.source, spec.resource, request);
      if (made.error) return json({ error: "no file a", got: made.error }, 500);
      const body = made.body;
      const id = body._nativeStreamId;
      if (typeof id !== "number") return json({ noId: true });
      if (url.pathname === "/hand-two-keys") {
        // The marker has two keys: the stream's number and another thing.
        // `ref`: both numbers name nothing (the analog of the variant).
        let native = id;
        let other = 0;
        if (spec.ref) native = 9999;
        else if (spec.read) await beginRead(body);
        if (spec.variant === "pumped") other = spec.ref ? 9998 : globalThis.__responseStreamCreate();
        if (spec.variant === "same") other = native;
        const marker =
          spec.variant === "length"
            ? { $native: native, $length: 3 }
            : spec.variant === "extra"
              ? { $native: native, x: 0 }
              : spec.variant === "plain"
                ? { $native: native }
                : { $native: native, $pumped: other };
        return json({ answer: await call("storage.put", { resource: spec.resource, key: spec.key, body: marker }) });
      }
      // /given-twice: the body put by its stream (after `read`: "none" or "end"), then named again by its number by hand.
      if (spec.read === "end") await readToEnd(body);
      const first = await call("storage.put", { resource: spec.resource, key: spec.keyA, body });
      const second = await call("storage.put", {
        resource: spec.resource,
        key: spec.keyB,
        body: { $native: id },
      });
      const nothing = await call("storage.put", {
        resource: spec.resource,
        key: spec.keyC,
        body: { $native: 9999 },
      });
      return json({ first, second, nothing });
    }
    if (url.pathname === "/refused-then") {
      // { source, state, refuse, then, resource }: the stream (`source`
      // "request", "file" or "own"; `state` "unread" or "begun") given the
      // ordinary way to a put that is refused for another reason (`refuse`
      // "key": a key that is not a string; "resource": a Resource there is
      // not), then `then` "read": the code reads it to its end, or "put":
      // the code gives it to a valid put at `second`.
      const spec = JSON.parse(url.searchParams.get("spec") || "{}");
      const made = await streamFor(spec.source, spec.resource, request);
      if (made.error) return json({ error: "no file a", got: made.error }, 500);
      const body = made.body;
      if (spec.state === "begun") await beginOnce(body);
      const args =
        spec.refuse === "key"
          ? { resource: spec.resource, key: 5, body }
          : { resource: "no-such-resource", key: "refused.bin", body };
      const refusedAnswer = await call("storage.put", args);
      if (spec.then === "read") return json({ refusedAnswer, afterwards: await afterwards(body) });
      const lockedAfter = body.locked;
      const second = await call("storage.put", { resource: spec.resource, key: spec.second, body });
      return json({ refusedAnswer, lockedAfter, second });
    }
    if (url.pathname === "/give-and-read") {
      // { source, state, resource, key }: the put is started and not awaited;
      // in the same turn the code reads the same stream. { call, read,
      // begun, lockedAfter }
      const spec = JSON.parse(url.searchParams.get("spec") || "{}");
      const made = await streamFor(spec.source, spec.resource, request);
      if (made.error) return json({ error: "no file a", got: made.error }, 500);
      const body = made.body;
      const begun = spec.state === "begun" ? await beginLength(body) : 0;
      const out = { bytes: 0, chunks: 0, firstByteOfEach: [], error: null };
      const pending = call("storage.put", { resource: spec.resource, key: spec.key, body });
      const reading = readAtOnce(body, out);
      const answer = await pending;
      const finished = await Promise.race([reading.then(() => true), sleep(10000).then(() => false)]);
      if (!finished) out.error = out.error || "the read did not end within 10 seconds";
      return json({ call: answer, read: out, begun, lockedAfter: body.locked });
    }
    const b = await request.json().catch(() => ({}));
    switch (url.pathname) {
      case "/put-string":
        return json({ answer: await call("storage.put", argsFor(b, b.body)) });
      case "/put-buffer": {
        const bytes = unhex(b.hex || "");
        const buffer = new ArrayBuffer(bytes.length);
        new Uint8Array(buffer).set(bytes);
        return json({ answer: await call("storage.put", argsFor(b, buffer)) });
      }
      case "/put-view": {
        const bytes = unhex(b.hex || "");
        // A view over a buffer of its own, not starting at 0: an
        // ArrayBufferView and nothing else.
        const padded = new Uint8Array(bytes.length + 7);
        padded.set(bytes, 3);
        const view = new Uint8Array(padded.buffer, 3, bytes.length);
        return json({ answer: await call("storage.put", argsFor(b, view)) });
      }
      case "/put-own-stream": {
        const stream = madeStream(b);
        const pending = call("storage.put", argsFor(b, stream));
        if (b.cancelAt !== undefined && b.cancelAt !== null) {
          const locked = stream.locked;
          const cancel = await stream.cancel("cancelled by the code").then(
            () => ({ cancelled: true }),
            (e) => ({ cancelThrew: message(e), isTypeError: e instanceof TypeError }),
          );
          return json({ answer: await pending, locked, cancel });
        }
        return json({ answer: await pending });
      }
      case "/put-locked": {
        const stream = madeStream({ hexChunks: ["00"] });
        stream.getReader();
        return json({ answer: await call("storage.put", argsFor(b, stream)) });
      }
      case "/put-read": {
        const stream = madeStream({ hexChunks: ["00"] });
        const reader = stream.getReader();
        for (;;) {
          const { done } = await reader.read();
          if (done) break;
        }
        reader.releaseLock();
        return json({ answer: await call("storage.put", argsFor(b, stream)) });
      }
      case "/put-none": {
        const values = {
          number: 5,
          null: null,
          boolean: true,
          object: { bytes: [1] },
          array: [1, 2],
        };
        if (b.kind === "blob") {
          if (typeof Blob === "undefined") return json({ answer: { skipped: "no Blob here" } });
          return json({ answer: await call("storage.put", argsFor(b, new Blob(["x"]))) });
        }
        if (b.kind === "undefined") {
          // No `body` at all.
          const args = { resource: b.resource, key: b.key };
          return json({ answer: await call("storage.put", args) });
        }
        return json({ answer: await call("storage.put", argsFor(b, values[b.kind])) });
      }
      case "/copy-after-replace": {
        const first = await call("storage.get", { resource: b.resource, key: b.from });
        if (!first || !first.ok) return json({ first, error: "no file to copy" });
        const replaced = await call("storage.put", {
          resource: b.resource,
          key: b.from,
          body: b.replaceWith,
        });
        // The stream was opened before the put above: it is the file as it
        // was, whatever the key holds now.
        const second = await call("storage.put", { resource: b.resource, key: b.to, body: first.ok.body });
        return json({ first: { ok: metadataOf(first.ok) }, replaced, second });
      }
      case "/named-again": {
        const ownPuts = [];
        for (let i = 0; i < Number(b.ownStreams || 0); i++) {
          ownPuts.push(
            await call("storage.put", { resource: b.resource, key: `own/${i}`, body: smallStream() }),
          );
        }
        const got = {};
        for (const name of b.bFirst ? ["b", "a"] : ["a", "b"]) {
          got[name] = await call("storage.get", { resource: b.resource, key: name });
        }
        if (!got.a || !got.a.ok || !got.b || !got.b.ok) return json({ error: "no files", got: { a: got.a && Object.keys(got.a), b: got.b && Object.keys(got.b) } });
        const aBody = got.a.ok.body;
        let drained;
        if (b.cancel) {
          drained = await aBody.cancel().then(
            () => ({ cancelled: true }),
            (e) => ({ threw: message(e) }),
          );
        } else {
          const reader = aBody.getReader();
          let length = 0;
          for (;;) {
            const { done, value } = await reader.read();
            if (done) break;
            length += value.length;
          }
          reader.releaseLock();
          drained = { length };
        }
        const put = await call("storage.put", { resource: b.resource, key: b.key, body: aBody });
        const bRead = await readAll(got.b.ok.body);
        return json({ ownPuts, drained, put, bRead });
      }
      case "/put-order": {
        // `mode` names the body: "string" (`text`), "drained" (the body of
        // the file `a`, read to its end first) or "hand" (`marker`, written
        // by hand); `content_type` is given as it is when present.
        let body;
        if (b.mode === "string") body = b.text;
        else if (b.mode === "hand") body = b.marker;
        else {
          const got = await call("storage.get", { resource: b.resource, key: "a" });
          if (!got || !got.ok) return json({ error: "no file a", got });
          const reader = got.ok.body.getReader();
          for (;;) {
            const { done } = await reader.read();
            if (done) break;
          }
          reader.releaseLock();
          body = got.ok.body;
        }
        const args = { resource: b.resource, key: b.key, body };
        if (b.content_type !== undefined) args.content_type = b.content_type;
        return json({ answer: await call("storage.put", args) });
      }
      case "/hand-markers": {
        const held = await call("storage.get", { resource: b.resource, key: "b" });
        if (!held || !held.ok) return json({ error: "no file b", held });
        const puts = [];
        for (let n = 0; n <= Number(b.count); n++) {
          for (const [kind, marker] of [
            ["native", { $native: n }],
            ["pumped", { $pumped: n }],
          ]) {
            const key = `hand-${kind}-${n}`;
            puts.push({ key, answer: await call("storage.put", { resource: b.resource, key, body: marker }) });
          }
        }
        return json({ puts, bRead: await readAll(held.ok.body) });
      }
      case "/own-stream-puts-held": {
        for (let i = 0; i < Number(b.count || 4); i++) {
          call("storage.put", {
            resource: b.resource,
            key: `${b.keyPrefix || "held"}/${i}.bin`,
            body: stalledStream(),
          });
        }
        await sleep(Number(b.holdMs || 20000));
        return json({ held: true });
      }
      case "/own-stream-puts-oom": {
        for (let i = 0; i < Number(b.count || 4); i++) {
          call("storage.put", {
            resource: b.resource,
            key: `${b.keyPrefix || "held"}/${i}.bin`,
            body: stalledStream(),
          });
        }
        await sleep(300);
        return json({ length: new Array(2 ** 27).fill(0).length });
      }
      case "/pumped-cancel": {
        const enc = new TextEncoder();
        const id = globalThis.__responseStreamCreate();
        let settled = false;
        const started = call("storage.put", {
          resource: b.resource,
          key: b.key,
          body: { $pumped: id },
        }).then((answer) => {
          settled = true;
          return answer;
        });
        const steps = {};
        try {
          await globalThis.__responseStreamWrite(id, enc.encode(b.chunks[0]));
          await globalThis.__responseStreamWrite(id, enc.encode(b.chunks[1]));
        } catch (e) {
          steps.writeThrew = message(e);
        }
        const cancel = {};
        try {
          globalThis.__nativeStreamCancel(id);
          cancel.ok = true;
        } catch (e) {
          cancel.threw = message(e);
        }
        if (b.variant === "end") {
          try {
            await globalThis.__responseStreamWrite(id, enc.encode(b.chunks[2]));
            globalThis.__responseStreamEnd(id);
          } catch (e) {
            steps.finishThrew = message(e);
          }
          return json({ cancel, steps, answer: await started });
        }
        await sleep(500);
        return json({ cancel, steps, settledBeforeAnswer: settled });
      }
      case "/own-stream-puts": {
        const count = Number(b.count || 16);
        const pending = [];
        for (let i = 0; i < count; i++) {
          pending.push(
            call("storage.put", {
              resource: b.resource,
              key: `${b.keyPrefix || "held"}/${i}.bin`,
              body: stalledStream(),
            }),
          );
        }
        const seventeenth = await call("storage.put", {
          resource: b.resource,
          key: `${b.keyPrefix || "held"}/seventeenth.bin`,
          body: stalledStream(),
        });
        return json({ seventeenth });
      }
    }
    return json({ error: "no such route" }, 404);
  },
};
