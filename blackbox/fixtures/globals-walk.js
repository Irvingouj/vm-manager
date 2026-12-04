// An Application that says which globals its code has (CONTRACT.md, "A
// project is type-checked against what the platform serves: The
// declarations and the running program cannot drift apart unseen"), at
// load and in a request.
//
// POST /report   body: { names: [names], members: [ { path, kind, members } ] }
//   JSON { atLoad, inRequest, members, made }: atLoad and inRequest each
//   { own: [the own property names of globalThis, enumerable or not,
//   strings only], typeofs: { name: the `typeof globalThis[name]` of each
//   name sent, or "threw: ..." } }; members: for each row sent, in the
//   request, { path, kind, absent: [its members that are not there],
//   found: whether `path` names an object at all }; made: the classes an
//   instance was made of (see INSTANCES), each "ok" or what it threw.
//
// A row's `path` is a name of globalThis or a dotted path from it
// (`crypto.subtle`); its `kind` says where a member is looked for:
//   "namespace": on the object (`member in object`);
//   "static": on the class itself (`member in Class`);
//   "prototype": on an instance made by INSTANCES, else on
//     `Class.prototype` (`in`, inherited members included);
//   "any": any of the three.
//
// At load the names to ask about are not known yet, so it keeps the
// `typeof` of every property name on globalThis and its prototypes then;
// a name sent that was on none of them was `"undefined"` at load.

const typeofOf = (scope, name) => {
  try {
    return typeof scope[name];
  } catch (e) {
    return "threw: " + String((e && e.message) || e);
  }
};

const everyName = (scope) => {
  const seen = new Map();
  for (let o = scope; o !== null && o !== undefined; o = Object.getPrototypeOf(o)) {
    for (const name of Object.getOwnPropertyNames(o)) {
      if (!seen.has(name)) seen.set(name, typeofOf(scope, name));
    }
  }
  return seen;
};

// The classes an instance is made of (or, for `Crypto`, `SubtleCrypto` and
// `Performance`, taken: the one the platform gives), each with no effect
// outside the Application: nothing is sent, nothing stored.
const controllerOf = (make) => {
  let controller;
  make((c) => {
    controller = c;
  });
  return controller;
};
const INSTANCES = {
  Crypto: () => crypto,
  SubtleCrypto: () => crypto.subtle,
  Performance: () => performance,
  CryptoKey: () => crypto.subtle.importKey("raw", new Uint8Array(16), "AES-GCM", true, ["encrypt"]),
  ReadableStreamDefaultController: () =>
    controllerOf((keep) => new ReadableStream({ start: keep })),
  ReadableByteStreamController: () =>
    controllerOf((keep) => new ReadableStream({ type: "bytes", start: keep })),
  ReadableStreamBYOBReader: () => new ReadableStream({ type: "bytes" }).getReader({ mode: "byob" }),
  WritableStreamDefaultController: () => controllerOf((keep) => new WritableStream({ start: keep })),
  TransformStreamDefaultController: () =>
    controllerOf((keep) => new TransformStream({ start: keep })),
  AbortController: () => new AbortController(),
  AbortSignal: () => AbortSignal.abort(),
  Blob: () => new Blob(["x"]),
  ByteLengthQueuingStrategy: () => new ByteLengthQueuingStrategy({ highWaterMark: 1 }),
  CompressionStream: () => new CompressionStream("gzip"),
  CountQueuingStrategy: () => new CountQueuingStrategy({ highWaterMark: 1 }),
  CustomEvent: () => new CustomEvent("x", { detail: 1 }),
  DOMException: () => new DOMException("x", "AbortError"),
  DecompressionStream: () => new DecompressionStream("gzip"),
  ErrorEvent: () => new ErrorEvent("error"),
  Event: () => new Event("x"),
  EventTarget: () => new EventTarget(),
  File: () => new File(["x"], "x.txt"),
  FormData: () => new FormData(),
  Headers: () => new Headers({ a: "b" }),
  PromiseRejectionEvent: () =>
    new PromiseRejectionEvent("unhandledrejection", { promise: Promise.resolve(1), reason: 1 }),
  ReadableStream: () => new ReadableStream(),
  Request: () => new Request("https://example.test/a"),
  Response: () => new Response("x"),
  TextDecoder: () => new TextDecoder(),
  TextDecoderStream: () => new TextDecoderStream(),
  TextEncoder: () => new TextEncoder(),
  TextEncoderStream: () => new TextEncoderStream(),
  TransformStream: () => new TransformStream(),
  URL: () => new URL("https://example.test/a?b=c"),
  URLPattern: () => new URLPattern({ pathname: "/a/:b" }),
  URLSearchParams: () => new URLSearchParams("a=b"),
  WritableStream: () => new WritableStream(),
  ReadableStreamDefaultReader: () => new ReadableStream().getReader(),
  WritableStreamDefaultWriter: () => new WritableStream().getWriter(),
};

const at = (path) => {
  let o = globalThis;
  for (const part of path.split(".")) {
    if (o === null || o === undefined) return undefined;
    try {
      o = o[part];
    } catch {
      return undefined;
    }
  }
  return o;
};

const has = (o, member) => {
  if (o === null || o === undefined) return false;
  try {
    return member in Object(o);
  } catch {
    return false;
  }
};

const lookMembers = async (rows) => {
  const made = {};
  const instances = {};
  for (const [name, make] of Object.entries(INSTANCES)) {
    try {
      const instance = await make();
      if (instance === undefined || instance === null) throw new Error("none made");
      instances[name] = instance;
      made[name] = "ok";
    } catch (e) {
      made[name] = "threw: " + String((e && e.message) || e);
    }
  }
  const out = rows.map(({ path, kind, members }) => {
    const o = at(path);
    const found = o !== undefined && o !== null;
    const proto = found && typeof o === "function" ? o.prototype : undefined;
    const instance = instances[path];
    const there = (m) => {
      if (kind === "namespace" || kind === "static") return has(o, m);
      if (kind === "prototype") return instance !== undefined ? has(instance, m) : has(proto, m);
      return has(o, m) || has(proto, m) || has(instance, m);
    };
    return { path, kind, found, absent: members.filter((m) => !there(m)) };
  });
  return { members: out, made };
};

// POST /transfer   body: { names: [the members of `Transferable`] }
//   JSON { <name>: { sameClass, original } | "cannot make" |
//   "threw: ..." }: for each name the walk can make one of, one is made and
//   `structuredClone(x, { transfer: [x] })` is called; `sameClass` says
//   whether the clone is an instance of the same class; `original` says
//   what became of the one transferred: for an ArrayBuffer its
//   `byteLength`, for a ReadableStream or WritableStream its `locked`, for
//   a TransformStream `locked` of its readable and its writable.
const TRANSFERABLE = {
  ArrayBuffer: () => new ArrayBuffer(8),
  ReadableStream: () => new ReadableStream(),
  WritableStream: () => new WritableStream(),
  TransformStream: () => new TransformStream(),
};
const afterTransfer = (name, x) => {
  if (name === "ArrayBuffer") return { byteLength: x.byteLength };
  if (name === "TransformStream") return { readable: x.readable.locked, writable: x.writable.locked };
  return { locked: x.locked };
};
const transfer = (names) => {
  const out = {};
  for (const name of names) {
    const make = TRANSFERABLE[name];
    if (!make) {
      out[name] = "cannot make";
      continue;
    }
    try {
      const x = make();
      const clone = structuredClone(x, { transfer: [x] });
      out[name] = {
        sameClass: clone instanceof globalThis[name],
        original: afterTransfer(name, x),
      };
    } catch (e) {
      out[name] = "threw: " + String((e && e.message) || e);
    }
  }
  return out;
};

const atLoadOwn = Object.getOwnPropertyNames(globalThis);
const atLoadTypes = everyName(globalThis);

globalThis.default = {
  async fetch(request) {
    const url = new URL(request.url);
    if (url.pathname === "/transfer" && request.method === "POST") {
      const asked = await request.json();
      return new Response(JSON.stringify(transfer(asked.names ?? [])), {
        headers: { "content-type": "application/json" },
      });
    }
    if (url.pathname !== "/report" || request.method !== "POST") return new Response("globals-walk");
    const asked = await request.json();
    const names = asked.names ?? [];
    const atLoad = { own: atLoadOwn, typeofs: {} };
    const inRequest = { own: Object.getOwnPropertyNames(globalThis), typeofs: {} };
    for (const name of names) {
      atLoad.typeofs[name] = atLoadTypes.has(name) ? atLoadTypes.get(name) : "undefined";
      inRequest.typeofs[name] = typeofOf(globalThis, name);
    }
    const { members, made } = await lookMembers(asked.members ?? []);
    return new Response(JSON.stringify({ atLoad, inRequest, members, made }), {
      headers: { "content-type": "application/json" },
    });
  },
};
