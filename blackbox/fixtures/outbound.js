// An Application that calls the outside with plain `fetch` (CONTRACT.md,
// "Outbound calls"; blackbox/tests/outbound_*.rs). It reports what each
// call resolved to or how it rejected, so that a test can see what Application
// code sees.
//
// A report is JSON: { resolved: { status, statusText, url, redirected, ok,
// headers: [[name, value], ...], bodyIsStream, length, fnv, text } } or
// { rejected: { name, message, isError, refused, failure } }. A body that
// failed while it was read: resolved.readFailed (a message), with
// resolved.length the bytes read before.
//
// Routes:
//   POST /call  { url, method, headers, redirect, as, read, body }
//       one fetch. `headers` an object, or an array of [name, value].
//       `as` is "request" to make a `Request` of (url, init) first.
//       `read` is "bytes" (default: read the answer to its end and report
//       its length and fnv and, up to 64 KiB, its text), or "none".
//       `body` is null, or { kind, ... }:
//         string { text }, bytes { length }, arraybuffer { length },
//         view { length } (a view over a larger buffer), dataview { length },
//         stream { chunks: [<text>...], size, count, failAt, pauseMs }
//         (a stream of the code's own), params { pairs }, form { fields },
//         blob { text, type }
//   GET or POST /pass?url=&method=&redirect=
//       `return fetch(url)`: the answer given back as the response.
//   GET or POST /pass-new?url=
//       `new Response(answer.body, { status, headers })`.
//   POST /pass-request
//       `new Response(request.body)`.
//   POST /send-request-body?url=&method=&type=
//       fetch(url, { method, body: request.body }); reports the answer's
//       status and text.
//   POST /pass-on-unawaited?url=&method=&ms=
//       fetch(url, { method, body: request.body }) started and not awaited;
//       the request answers { started: true } after `ms` (200) while the
//       client may still be sending (blackbox/tests/body_passed_on_request_ends.rs)
//   GET /wait?ms=          answers { waited } after `ms`
//                          (blackbox/tests/body_served_across_connection_limit_timing.rs)
//   POST /read-own-body?form=buffer|reader
//       reads the request's own body itself, `arrayBuffer()` (form buffer)
//       or a reader's `read()` until `done` (form reader), and prints
//       `read whole <n>` / `read rejected` or `stream done <n>` /
//       `stream rejected`; answers { ok: true }
//       (blackbox/tests/body_passed_on_request_ends.rs)
//   POST /send-file-held { url, method, resource, key, holdMs }
//       a stored file's `body` as the call's body, not awaited; the request
//       answers { started: true } after `holdMs`
//   POST /send-file { url, method, resource, key }
//       a stored file's `body` as the call's body (the raw host interface).
//   POST /send-drained { url, resource, source }
//       a body named to a call again after it was read to its end, with the
//       stored file `b` got and held unread beside it. `source` is "file"
//       (the body of the stored file `a`, got and drained) or "answer" (the
//       body of the answer of a first call to `<url>/first`, drained); then
//       `fetch(<url>/upload, { method: "PUT", body })`; then `b`'s body is
//       read: { sent: { status } | { rejected }, bRead: { length, bs,
//       others } | { threw } }
//   POST /hand-two-keys?spec={ source, resource, url, variant, read, ref }
//   POST /given-twice?spec={ source, resource, url, read }
//       a body marker of two keys written by hand, and a body named again by
//       its number (see storage_stream_put.js's routes of the same names);
//       `source` "file" (the stored file `a`) or "request" (its own body)
//   POST /refused-then?spec={ source, state, refuse, then, resource, url, bad }
//       a stream given the ordinary way to a call refused for a reason of
//       its own, then read by the code or given to a valid call
//   POST /refused-large?spec={ state, refuse, then, chunks, chunkBytes, url, bad }
//       the same with a stream of the code's own of `chunks` chunks of
//       `chunkBytes` bytes that counts how often its `pull` is called: after
//       the refusal, whether it is locked; with `then` "put", a second call
//       to `<url>/second` with it; then read to its end by the code:
//       { refusedAnswer, pulledAtRefusal, lockedAfter, second?, afterwards,
//         pulledAtEnd } (`pulledAtEnd` counted 300 ms after the rest)
//   POST /give?spec={ source, state, resource, url }
//       a call with the whole stream or what is left after one read
//   POST /give-and-read?spec={ source, state, resource, url }
//       a call started and not awaited, the same stream read at once
//   POST /order { url, resource, kind, marker }
//       one `PUT <url>/x` whose body is a string, a stored file's body
//       drained or cancelled first, or `marker` written by hand: { answer }
//   POST /put-answer { url, resource, key }
//       the answer's body put into Storage as it is.
//   GET /text?url=         the answer read with text(); { status, text }.
//   GET /at-load           what a call made while the script loaded got.
//   GET /after-request?url=  a call made 300 ms after the request ended.
//   GET /many?url=&n=      n calls at once, each read to its end:
//       { results: [{ i, ok | failure | refused, ms }] } in the order made.
//   POST /call-held { url, holdMs }
//       one POST whose own body is a stream that gives 1 KiB and then
//       never yields, started and not awaited; then the request is held for
//       `holdMs` (none: it answers at once, the call under way) and answers
//       { started: true } (blackbox/tests/process_fault_operations.rs).
//   GET /whoami            ctx.user().
//   GET /flood?url=&n=&pad=&settle=
//       n calls made in a loop, none awaited, each with a header of `pad`
//       bytes; then every one awaited (or, with `settle` ms, only that long;
//       or, with `still` ms, until the number not yet answered has not
//       changed for that long): { resolved, refused: { reason: n },
//       failed: { kind: n }, pending }.
//   GET /hold-then-read?url=&ms=
//       the answer's headers, then nothing for `ms`, then the body read:
//       { status, readFailed?, length }.
//   GET /hold-pieces?url=&n=&ms=
//       n calls made at once (each awaited to its headers), one piece of each
//       answer's body read, the rest left unread; then nothing for `ms`;
//       { held: <n answered>, pieces: [<bytes of the first piece>...] }.

const enc = new TextEncoder();
const message = (e) => String((e && e.message) || e);
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

// Resolves once `count()` has not changed for `still` ms (looked at every
// 50 ms): the calls that are answered at all have been.
const untilStill = async (count, still) => {
  let last = count();
  let since = Date.now();
  for (;;) {
    await sleep(50);
    const now = count();
    if (now !== last) {
      last = now;
      since = Date.now();
    } else if (Date.now() - since >= still) {
      return;
    }
  }
};

const json = (value, status = 200) =>
  new Response(JSON.stringify(value), {
    status,
    headers: { "content-type": "application/json" },
  });

function rejection(e) {
  return {
    name: e && e.name,
    message: message(e),
    isError: e instanceof Error,
    refused: e && e.refused,
    failure: e && e.failure,
    kind: e && e.kind,
    refusal: e && e.refusal,
    fix: e && e.fix,
    detail: e && e.detail,
    ctor: e && e.constructor && e.constructor.name,
  };
}

function fnvStart() {
  return 0x811c9dc5 >>> 0;
}
function fnvBytes(hash, bytes) {
  let h = hash;
  for (let i = 0; i < bytes.length; i++) h = Math.imul((h ^ bytes[i]) >>> 0, 0x01000193) >>> 0;
  return h;
}

// What `fetch` was handed at load, when no request is in flight.
let atLoad;
try {
  atLoad = fetch("https://example.com/at-load-secret-path?q=at-load-secret-query").then(
    (a) => ({ resolved: a.status }),
    (e) => ({ rejected: rejection(e) }),
  );
} catch (e) {
  atLoad = Promise.resolve({ threw: rejection(e) });
}

function pattern(length, seed) {
  const bytes = new Uint8Array(length);
  for (let i = 0; i < length; i++) bytes[i] = (i + (seed || 0)) % 251;
  return bytes;
}

function streamOf(spec) {
  const chunks = Array.isArray(spec.chunks) ? spec.chunks.map((t) => enc.encode(t)) : [];
  const count = spec.count || 0;
  const size = spec.size || 0;
  let i = 0;
  const total = chunks.length + count;
  return new ReadableStream({
    async pull(controller) {
      if (spec.failAt !== undefined && spec.failAt !== null && i === spec.failAt) {
        controller.error(new Error("the code's own stream failed"));
        return;
      }
      if (i >= total) {
        controller.close();
        return;
      }
      if (spec.pauseMs) await sleep(spec.pauseMs);
      controller.enqueue(i < chunks.length ? chunks[i] : pattern(size, 0));
      i += 1;
    },
  });
}

function bodyOf(spec, request) {
  if (!spec) return undefined;
  switch (spec.kind) {
    case "string":
      return spec.text;
    case "bytes":
      return pattern(spec.length, 1);
    case "arraybuffer":
      return pattern(spec.length, 1).buffer;
    case "view": {
      const padded = pattern(spec.length + 9, 1);
      return new Uint8Array(padded.buffer, 4, spec.length);
    }
    case "dataview": {
      const padded = pattern(spec.length + 9, 1);
      return new DataView(padded.buffer, 4, spec.length);
    }
    case "stream":
      return streamOf(spec);
    case "params":
      return new URLSearchParams(spec.pairs);
    case "form": {
      const form = new FormData();
      for (const [k, v] of Object.entries(spec.fields)) form.append(k, v);
      return form;
    }
    case "blob":
      return new Blob([spec.text], { type: spec.type || "" });
    case "stalling": {
      // 1 KiB, then nothing for ever.
      let sent = false;
      return new ReadableStream({
        pull(controller) {
          if (sent) return new Promise(() => {});
          sent = true;
          controller.enqueue(pattern(1024, 0));
          return undefined;
        },
      });
    }
    case "request-body":
      return request.body;
    default:
      throw new Error("the fixture does not know the body kind " + spec.kind);
  }
}

async function describe(answer, read) {
  const out = {
    status: answer.status,
    statusText: answer.statusText,
    url: answer.url,
    redirected: answer.redirected,
    ok: answer.ok,
    type: answer.type,
    headers: [...answer.headers],
    bodyIsStream: typeof ReadableStream !== "undefined" && answer.body instanceof ReadableStream,
  };
  if (read === "none") return out;
  let length = 0;
  let hash = fnvStart();
  let chunks = 0;
  let maxChunk = 0;
  const kept = [];
  try {
    const reader = answer.body ? answer.body.getReader() : null;
    for (;;) {
      if (!reader) break;
      const { done, value } = await reader.read();
      if (done) break;
      const bytes = value instanceof Uint8Array ? value : new Uint8Array(value);
      length += bytes.length;
      chunks += 1;
      maxChunk = Math.max(maxChunk, bytes.length);
      hash = fnvBytes(hash, bytes);
      if (length <= 65536) kept.push(bytes);
    }
  } catch (e) {
    out.readFailed = message(e);
  }
  out.length = length;
  out.chunks = chunks;
  out.maxChunk = maxChunk;
  out.fnv = hash;
  if (length <= 65536) out.text = new TextDecoder().decode(concat(kept));
  return out;
}

function concat(parts) {
  let n = 0;
  for (const p of parts) n += p.length;
  const all = new Uint8Array(n);
  let at = 0;
  for (const p of parts) {
    all.set(p, at);
    at += p.length;
  }
  return all;
}

async function call(spec, request) {
  const init = {};
  if (spec.method !== undefined) init.method = spec.method;
  if (spec.headers !== undefined) init.headers = spec.headers;
  if (spec.gen) {
    // `count` headers of `size` bytes each, made here.
    const made = {};
    const value = "h".repeat(spec.gen.size);
    for (let i = 0; i < spec.gen.count; i++) made["x-gen-" + i] = value;
    init.headers = made;
  }
  if (spec.redirect !== undefined) init.redirect = spec.redirect;
  const body = bodyOf(spec.body, request);
  if (body !== undefined) init.body = body;
  try {
    const answer =
      spec.as === "request"
        ? await fetch(new Request(spec.url, init))
        : await fetch(spec.url, init);
    return { resolved: await describe(answer, spec.read) };
  } catch (e) {
    return { rejected: rejection(e) };
  }
}

// The raw interface, by hand: the binding's own answer as it came.
function rawFetch(args) {
  return new Promise((resolve) => {
    const timer = setTimeout(() => resolve({ timeout: true }), 12000);
    try {
      globalThis.__nativeBindingInvoke(
        "__vm_fetch",
        "fetch",
        args,
        (v) => {
          clearTimeout(timer);
          resolve({ resolved: v });
        },
        (e) => {
          clearTimeout(timer);
          resolve({ rejected: message(e) });
        },
      );
    } catch (e) {
      clearTimeout(timer);
      resolve({ threw: message(e) });
    }
  });
}

// The stream the two routes below work on: the stored file `a`'s body or the
// request's own.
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
  const got = await env.VM.invoke("storage.get", { resource, key: "a" });
  if (!got || !got.ok) return { error: got };
  return { body: got.ok.body };
}

// A stream of the code's own of `chunks` chunks of `chunkBytes` bytes of the
// pattern `index % 251`, and how often its `pull` was called.
function countedStream(chunks, chunkBytes) {
  const state = { pulled: 0, sent: 0 };
  const body = new ReadableStream({
    pull(controller) {
      state.pulled += 1;
      if (state.sent >= chunks) {
        controller.close();
        return;
      }
      const chunk = new Uint8Array(chunkBytes);
      const at = state.sent * chunkBytes;
      for (let i = 0; i < chunkBytes; i++) chunk[i] = (at + i) % 251;
      state.sent += 1;
      controller.enqueue(chunk);
    },
  });
  return { body, state };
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
  async fetch(request, ctx) {
    const url = new URL(request.url);
    const q = (name) => url.searchParams.get(name);
    switch (url.pathname) {
      case "/call": {
        const spec = await request.json();
        return json(await call(spec, request));
      }
      case "/pass": {
        const init = {};
        if (q("method")) init.method = q("method");
        if (q("redirect")) init.redirect = q("redirect");
        return fetch(q("url"), init);
      }
      case "/pass-new": {
        const answer = await fetch(q("url"));
        return new Response(answer.body, { status: answer.status, headers: answer.headers });
      }
      case "/pass-request":
        return new Response(request.body);
      case "/send-request-body": {
        const init = { method: q("method") || "POST", body: request.body };
        if (q("type")) init.headers = { "content-type": q("type") };
        try {
          const answer = await fetch(q("url"), init);
          return json({ status: answer.status, text: await answer.text() });
        } catch (e) {
          return json({ rejected: rejection(e) });
        }
      }
      case "/wait": {
        await sleep(Number(q("ms") || "0"));
        return json({ waited: Number(q("ms") || "0") });
      }
      case "/read-own-body": {
        if (q("form") === "reader") {
          try {
            const reader = request.body.getReader();
            let total = 0;
            for (;;) {
              const { done, value } = await reader.read();
              if (done) break;
              total += value.length;
            }
            console.log("stream done " + total);
          } catch (e) {
            console.log("stream rejected");
          }
        } else {
          try {
            const bytes = new Uint8Array(await request.arrayBuffer());
            console.log("read whole " + bytes.length);
          } catch (e) {
            console.log("read rejected");
          }
        }
        return json({ ok: true });
      }
      case "/pass-on-unawaited": {
        try {
          fetch(q("url"), { method: q("method") || "POST", body: request.body }).then(
            () => {},
            () => {},
          );
        } catch (e) {
          return json({ threw: message(e) }, 500);
        }
        await sleep(Number(q("ms") || "200"));
        return json({ started: true });
      }
      case "/send-file-held": {
        const b = await request.json();
        const got = await env.VM.invoke("storage.get", { resource: b.resource, key: b.key });
        if (!got || !got.ok) return json({ storage: got }, 500);
        try {
          fetch(b.url, { method: b.method || "PUT", body: got.ok.body }).then(
            () => {},
            () => {},
          );
        } catch (e) {
          return json({ threw: message(e) }, 500);
        }
        await sleep(Number(b.holdMs || 200));
        return json({ started: true });
      }
      case "/send-file": {
        const b = await request.json();
        const got = await env.VM.invoke("storage.get", { resource: b.resource, key: b.key });
        if (!got || !got.ok) return json({ storage: got }, 500);
        try {
          const answer = await fetch(b.url, { method: b.method || "PUT", body: got.ok.body });
          return json({ status: answer.status, text: await answer.text() });
        } catch (e) {
          return json({ rejected: rejection(e) });
        }
      }
      case "/send-drained": {
        const b = await request.json();
        const drain = async (stream) => {
          const reader = stream.getReader();
          for (;;) {
            const { done } = await reader.read();
            if (done) break;
          }
          reader.releaseLock();
        };
        let body;
        let held;
        if (b.source === "answer") {
          const first = await fetch(b.url + "/first");
          body = first.body;
          held = await env.VM.invoke("storage.get", { resource: b.resource, key: "b" });
          await drain(body);
        } else {
          const a = await env.VM.invoke("storage.get", { resource: b.resource, key: "a" });
          body = a.ok.body;
          held = await env.VM.invoke("storage.get", { resource: b.resource, key: "b" });
          await drain(body);
        }
        if (!held || !held.ok) return json({ error: "no file b", held });
        let sent;
        try {
          const answer = await fetch(b.url + "/upload", { method: "PUT", body });
          sent = { status: answer.status };
        } catch (e) {
          sent = { rejected: message(e) };
        }
        let bRead;
        try {
          const reader = held.ok.body.getReader();
          let length = 0;
          let bs = 0;
          for (;;) {
            const { done, value } = await reader.read();
            if (done) break;
            length += value.length;
            for (let i = 0; i < value.length; i++) if (value[i] === 66) bs += 1;
          }
          bRead = { length, bs, others: length - bs };
        } catch (e) {
          bRead = { threw: message(e) };
        }
        return json({ sent, bRead });
      }
      case "/hand-two-keys": {
        const spec = JSON.parse(q("spec") || "{}");
        const made = await streamFor(spec.source, spec.resource, request);
        if (made.error) return json({ error: "no file a", got: made.error }, 500);
        const id = made.body._nativeStreamId;
        if (typeof id !== "number") return json({ noId: true });
        let native = id;
        let other = 0;
        if (spec.ref) native = 9999;
        else if (spec.read) {
          const reader = made.body.getReader();
          await reader.read();
          reader.releaseLock();
        }
        if (spec.variant === "pumped") other = spec.ref ? 9998 : globalThis.__responseStreamCreate();
        if (spec.variant === "same") other = native;
        const marker =
          spec.variant === "length"
            ? { $native: native, $length: 3 }
            : spec.variant === "extra"
              ? { $native: native, x: 0 }
              : { $native: native, $pumped: other };
        return json({
          answer: await rawFetch({ url: spec.url + "/x", method: "PUT", headers: [], body: marker }),
        });
      }
      case "/given-twice": {
        // The body sent by the stream itself (after `read` "end", read to
        // its end first), then named again by its number by hand; a third
        // call names `{ $native: 9999 }`.
        const spec = JSON.parse(q("spec") || "{}");
        const made = await streamFor(spec.source, spec.resource, request);
        if (made.error) return json({ error: "no file a", got: made.error }, 500);
        const id = made.body._nativeStreamId;
        if (typeof id !== "number") return json({ noId: true });
        if (spec.read === "end") await readToEnd(made.body);
        let first;
        try {
          const answer = await fetch(spec.url + "/first", { method: "PUT", body: made.body });
          first = { status: answer.status, text: await answer.text() };
        } catch (e) {
          first = { rejected: rejection(e) };
        }
        const second = await rawFetch({
          url: spec.url + "/second", method: "PUT", headers: [], body: { $native: id },
        });
        const nothing = await rawFetch({
          url: spec.url + "/nothing", method: "PUT", headers: [], body: { $native: 9999 },
        });
        return json({ first, second, nothing });
      }
      case "/refused-then": {
        // { source, state, refuse, then, resource, url }: the stream given
        // the ordinary way to a `fetch` that is refused for another reason
        // (`refuse` "host": `spec.bad`, a host not on the list; "url": an
        // address that is none), then read to its end by the code, or given
        // to a valid call to `<url>/second`.
        const spec = JSON.parse(q("spec") || "{}");
        const made = await streamFor(spec.source, spec.resource, request);
        if (made.error) return json({ error: "no file a", got: made.error }, 500);
        const body = made.body;
        if (spec.state === "begun") await beginOnce(body);
        const target = spec.refuse === "host" ? spec.bad + "/x" : "https://[not an address/x";
        let refusedAnswer;
        try {
          const answer = await fetch(target, { method: "POST", body });
          refusedAnswer = { status: answer.status, text: await answer.text() };
        } catch (e) {
          refusedAnswer = { rejected: rejection(e) };
        }
        if (spec.then === "read") return json({ refusedAnswer, afterwards: await afterwards(body) });
        const lockedAfter = body.locked;
        let second;
        try {
          const answer = await fetch(spec.url + "/second", { method: "POST", body });
          second = { status: answer.status, text: await answer.text() };
        } catch (e) {
          second = { rejected: rejection(e) };
        }
        return json({ refusedAnswer, lockedAfter, second });
      }
      case "/refused-large": {
        const spec = JSON.parse(q("spec") || "{}");
        const { body, state } = countedStream(spec.chunks, spec.chunkBytes);
        if (spec.state === "begun") await beginOnce(body);
        const target = spec.refuse === "host" ? spec.bad + "/x" : "https://[not an address/x";
        let refusedAnswer;
        try {
          const answer = await fetch(target, { method: "POST", body });
          refusedAnswer = { status: answer.status, text: await answer.text() };
        } catch (e) {
          refusedAnswer = { rejected: rejection(e) };
        }
        const out = { refusedAnswer, pulledAtRefusal: state.pulled, lockedAfter: body.locked };
        if (spec.then === "put") {
          try {
            const answer = await fetch(spec.url + "/second", { method: "POST", body });
            out.second = { status: answer.status, text: await answer.text() };
          } catch (e) {
            out.second = { rejected: rejection(e) };
          }
        }
        out.afterwards = await afterwards(body);
        await sleep(300);
        out.pulledAtEnd = state.pulled;
        return json(out);
      }
      case "/give":
      case "/give-and-read": {
        const spec = JSON.parse(q("spec") || "{}");
        const made = await streamFor(spec.source, spec.resource, request);
        if (made.error) return json({ error: "no file a", got: made.error }, 500);
        const body = made.body;
        const begun = spec.state === "begun" ? await beginLength(body) : 0;
        const out = { bytes: 0, chunks: 0, firstByteOfEach: [], error: null };
        const pending = fetch(spec.url + "/give", { method: "POST", body }).then(
          async (a) => ({ status: a.status, text: await a.text() }),
          (e) => ({ rejected: rejection(e) }),
        );
        if (url.pathname === "/give") return json({ call: await pending, begun });
        const reading = readAtOnce(body, out);
        const answer = await pending;
        const finished = await Promise.race([reading.then(() => true), sleep(10000).then(() => false)]);
        if (!finished) out.error = out.error || "the read did not end within 10 seconds";
        return json({ call: answer, read: out, begun, lockedAfter: body.locked });
      }
      case "/order": {
        // { url, resource, kind, marker }: one `PUT <url>/x`, its body
        // being: "string"; "drained" (the stored file `a`'s body read to
        // its end); "cancelled" (the same, cancelled); or "hand" (`marker`,
        // written by hand, through the native binding). { answer }: for a
        // plain `fetch` { status, text } or { rejected }; for "hand" the
        // binding's own answer as it came.
        const b = await request.json();
        let out;
        try {
          if (b.kind === "hand") {
            out = await new Promise((resolve) => {
              const timer = setTimeout(() => resolve({ timeout: true }), 12000);
              try {
                globalThis.__nativeBindingInvoke(
                  "__vm_fetch",
                  "fetch",
                  { url: b.url + "/x", method: "PUT", headers: [], body: b.marker },
                  (v) => {
                    clearTimeout(timer);
                    resolve({ resolved: v });
                  },
                  (e) => {
                    clearTimeout(timer);
                    resolve({ rejected: message(e) });
                  },
                );
              } catch (e) {
                clearTimeout(timer);
                resolve({ threw: message(e) });
              }
            });
          } else {
            let body = "hello";
            if (b.kind !== "string") {
              const got = await env.VM.invoke("storage.get", { resource: b.resource, key: "a" });
              if (!got || !got.ok) return json({ storage: got }, 500);
              body = got.ok.body;
              if (b.kind === "cancelled") {
                await body.cancel();
              } else {
                const reader = body.getReader();
                for (;;) {
                  const { done } = await reader.read();
                  if (done) break;
                }
                reader.releaseLock();
              }
            }
            const answer = await fetch(b.url + "/x", { method: "PUT", body });
            out = { status: answer.status, text: await answer.text() };
          }
        } catch (e) {
          out = { rejected: rejection(e) };
        }
        return json({ answer: out });
      }
      case "/call-held": {
        const b = await request.json();
        try {
          fetch(b.url, { method: "POST", body: bodyOf({ kind: "stalling" }, request) }).then(
            () => {},
            () => {},
          );
        } catch (e) {
          return json({ threw: message(e) }, 500);
        }
        if (b.holdMs) await sleep(Number(b.holdMs));
        return json({ started: true });
      }
      case "/put-answer": {
        const b = await request.json();
        try {
          const answer = await fetch(b.url);
          const put = await env.VM.invoke("storage.put", {
            resource: b.resource,
            key: b.key,
            body: answer.body,
          });
          return json({ status: answer.status, put });
        } catch (e) {
          return json({ rejected: rejection(e) });
        }
      }
      case "/text": {
        try {
          const answer = await fetch(q("url"));
          return json({ status: answer.status, text: await answer.text() });
        } catch (e) {
          return json({ rejected: rejection(e) });
        }
      }
      case "/at-load":
        return json({ atLoad: await atLoad });
      case "/after-request": {
        const target = q("url");
        setTimeout(async () => {
          try {
            const answer = await fetch(target);
            console.log("AFTER-RESOLVED " + answer.status);
          } catch (e) {
            console.log("AFTER-REJECTED " + JSON.stringify(rejection(e)));
          }
        }, 300);
        return json({ started: true });
      }
      case "/many": {
        const n = Number(q("n") || "1");
        const target = q("url");
        const began = Date.now();
        const results = await Promise.all(
          Array.from({ length: n }, async (_, i) => {
            const at = Date.now();
            try {
              const answer = await fetch(target + (target.includes("?") ? "&" : "?") + "i=" + i);
              await answer.text();
              return { i, ok: answer.status, ms: Date.now() - at };
            } catch (e) {
              return { i, rejected: rejection(e), ms: Date.now() - at };
            }
          }),
        );
        return json({ results, totalMs: Date.now() - began });
      }
      case "/flood": {
        const n = Number(q("n") || "1");
        const pad = "a".repeat(Number(q("pad") || "0"));
        const target = q("url");
        const counts = { resolved: 0, refused: {}, failed: {}, other: 0, readFailed: 0, pending: 0 };
        const bump = (m, k) => {
          m[k] = (m[k] || 0) + 1;
        };
        let settled = 0;
        const calls = [];
        for (let i = 0; i < n; i++) {
          const init = pad ? { headers: { "x-pad": pad } } : {};
          calls.push(
            fetch(target + "?i=" + i, init).then(
              async (a) => {
                try {
                  await a.text();
                  counts.resolved++;
                } catch (e) {
                  counts.readFailed++;
                }
                settled++;
              },
              (e) => {
                if (e && e.refused) bump(counts.refused, e.refused.refusal.reason);
                else if (e && e.failure) bump(counts.failed, e.failure.kind);
                else counts.other++;
                settled++;
              },
            ),
          );
        }
        if (q("settle")) await Promise.race([Promise.all(calls), sleep(Number(q("settle")))]);
        else if (q("still")) await Promise.race([Promise.all(calls), untilStill(() => settled, Number(q("still")))]);
        else await Promise.all(calls);
        counts.pending = n - settled;
        return json(counts);
      }
      case "/hold-then-read": {
        try {
          const answer = await fetch(q("url"));
          await sleep(Number(q("ms") || "0"));
          const out = { status: answer.status, length: 0 };
          try {
            const reader = answer.body.getReader();
            for (;;) {
              const { done, value } = await reader.read();
              if (done) break;
              out.length += value.length;
            }
          } catch (e) {
            out.readFailed = message(e);
          }
          return json(out);
        } catch (e) {
          return json({ rejected: rejection(e) });
        }
      }
      case "/hold-pieces": {
        const n = Number(q("n") || "1");
        const target = q("url");
        const readers = await Promise.all(
          Array.from({ length: n }, async (_, i) => {
            try {
              const answer = await fetch(target + (target.includes("?") ? "&" : "?") + "i=" + i);
              const reader = answer.body.getReader();
              const first = await reader.read();
              return { reader, length: first.done ? 0 : first.value.length };
            } catch (e) {
              return { threw: message(e) };
            }
          }),
        );
        await sleep(Number(q("ms") || "0"));
        return json({
          held: readers.filter((r) => r.reader).length,
          pieces: readers.map((r) => (r.reader ? r.length : r.threw)),
        });
      }
      case "/native-hand": {
        // Steps in `?steps=<json>`; the request's own body is left unread so
        // that its native stream can be named. Values are named: a string
        // "@name" (or "@name.member") in an argument is replaced by it.
        const steps = JSON.parse(q("steps"));
        const env = {};
        const outs = {};
        const started = {};
        const settled = {};
        const lookup = (ref) => ref.slice(1).split(".").reduce((v, k) => (v == null ? v : v[k]), env);
        const resolveDeep = (v) => {
          if (typeof v === "string" && v.startsWith("@")) return lookup(v);
          if (Array.isArray(v)) return v.map(resolveDeep);
          if (v && typeof v === "object") {
            const o = {};
            for (const k of Object.keys(v)) o[k] = resolveDeep(v[k]);
            return o;
          }
          return v;
        };
        const call = (args) =>
          new Promise((resolve) => {
            const timer = setTimeout(() => resolve({ timeout: true }), 12000);
            try {
              globalThis.__nativeBindingInvoke(
                "__vm_fetch",
                "fetch",
                args,
                (v) => {
                  clearTimeout(timer);
                  resolve({ resolved: v });
                },
                (e) => {
                  clearTimeout(timer);
                  resolve({ rejected: message(e) });
                },
              );
            } catch (e) {
              clearTimeout(timer);
              resolve({ threw: message(e) });
            }
          });
        const note = (name, out) => {
          outs[name] = out;
          env[name] = out;
          const body = out.resolved && out.resolved.ok && out.resolved.ok.body;
          if (body && body.$stream !== undefined) env[name + "Body"] = body.$stream;
        };
        for (const step of steps) {
          try {
            if (step.create) env[step.create] = globalThis.__responseStreamCreate();
            else if (step.reqbody) env[step.reqbody] = request.body._nativeStreamId;
            else if (step.call) note(step.call, await call(resolveDeep(step.args)));
            else if (step.start)
              started[step.start] = call(resolveDeep(step.args)).then((v) => {
                settled[step.start] = true;
                return v;
              });
            else if (step.cancel !== undefined) globalThis.__nativeStreamCancel(resolveDeep(step.cancel));
            else if (step.await) note(step.await, await started[step.await]);
            else if (step.write !== undefined) {
              const bytes = step.text !== undefined ? enc.encode(step.text) : pattern(step.bytes || 0, 3);
              const p = globalThis.__responseStreamWrite(resolveDeep(step.write), bytes);
              if (!step.nowait) await p;
            } else if (step.end !== undefined) globalThis.__responseStreamEnd(resolveDeep(step.end));
            else if (step.sleep) await sleep(step.sleep);
          } catch (e) {
            outs["step-threw-" + Object.keys(step)[0]] = message(e);
          }
        }
        return json({ outs, settled });
      }
      case "/globals":
        return json(Object.getOwnPropertyNames(globalThis).filter((n) => n.startsWith("__")));
      case "/native-seq": {
        // Several hand-made calls in one request; an argument object may
        // hold the string "$prev-body" as its `body`, which is replaced by
        // the body marker of the previous answer; "$request-body" by the
        // marker of this request's body when it can be had.
        const b = await request.json();
        const call = (args) =>
          new Promise((resolve) => {
            const timer = setTimeout(() => resolve({ timeout: true }), 5000);
            try {
              globalThis.__nativeBindingInvoke(
                "__vm_fetch",
                "fetch",
                args,
                (v) => {
                  clearTimeout(timer);
                  resolve({ resolved: v });
                },
                (e) => {
                  clearTimeout(timer);
                  resolve({ rejected: message(e) });
                },
              );
            } catch (e) {
              clearTimeout(timer);
              resolve({ threw: message(e) });
            }
          });
        const outs = [];
        let prev;
        for (const args of b.calls) {
          const made = { ...args };
          if (made.body === "$prev-body") made.body = prev;
          if (made.body === "$bytes") made.body = pattern(16, 1);
          if (made.body === "$arraybuffer") made.body = pattern(16, 1).buffer;
          if (made.body === "$stream") made.body = streamOf({ chunks: ["ab", "cd"] });
          if (made.body === "$request-body") made.body = request.body;
          if (made.body === "$params") made.body = new URLSearchParams([["a", "b"]]);
          const out = await call(made);
          outs.push(out);
          prev = out.resolved && out.resolved.ok ? out.resolved.ok.body : undefined;
        }
        return json({ outs });
      }
      case "/native-flood": {
        // `n` hand-made calls in a loop, none awaited, each with a header of
        // `pad` bytes; the answers counted by their shape.
        const n = Number(q("n") || "1");
        const pad = "a".repeat(Number(q("pad") || "0"));
        const target = q("url");
        const counts = {};
        let settled = 0;
        const calls = [];
        for (let i = 0; i < n; i++) {
          calls.push(
            new Promise((resolve) => {
              const done = (key) => {
                counts[key] = (counts[key] || 0) + 1;
                settled++;
                resolve();
              };
              try {
                globalThis.__nativeBindingInvoke(
                  "__vm_fetch",
                  "fetch",
                  { url: target + "?i=" + i, headers: pad ? [["x-pad", pad]] : [] },
                  (v) => {
                    if (v && v.ok) done("ok");
                    else if (v && v.error) done("error:" + v.error.kind);
                    else if (v && v.refused) done("refused:" + v.refused.refusal.reason);
                    else done("other:" + Object.keys(v || {}).join(","));
                  },
                  (e) => done("rejected"),
                );
              } catch (e) {
                done("threw");
              }
            }),
          );
        }
        if (q("settle")) await Promise.race([Promise.all(calls), sleep(Number(q("settle")))]);
        else if (q("still")) await Promise.race([Promise.all(calls), untilStill(() => settled, Number(q("still")))]);
        else await Promise.all(calls);
        return json({ counts, pending: n - settled });
      }
      case "/native": {
        // Calls the native binding by hand: { binding, command, args } from
        // the request's JSON; the answer or the rejection, as it comes.
        const b = await request.json();
        const out = await new Promise((resolve) => {
          const timer = setTimeout(() => resolve({ timeout: true }), b.waitMs || 5000);
          try {
            globalThis.__nativeBindingInvoke(
              b.binding === undefined ? "__vm_fetch" : b.binding,
              b.command === undefined ? "fetch" : b.command,
              b.args,
              (v) => {
                clearTimeout(timer);
                resolve({ resolved: v });
              },
              (e) => {
                clearTimeout(timer);
                resolve({ rejected: typeof e === "string" ? e : message(e), ctype: typeof e, detail: e && e.failure ? e.failure : undefined });
              },
            );
          } catch (e) {
            clearTimeout(timer);
            resolve({ threw: message(e) });
          }
        });
        return json(out);
      }
      case "/whoami":
        return json(ctx.user());
      default:
        return json({ route: url.pathname }, 404);
    }
  },
};
