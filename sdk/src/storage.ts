// A Storage handle (blackbox/CONTRACT.md, "Storage: Through the
// SDK"): each call is exactly one host operation (`storage.head`, `.get`,
// `.put`, `.delete`, `.list`) on `{ resource, as }` or `{ own: true, as }`. Arguments of the wrong
// type are a TypeError and nothing is sent; everything else (the key's
// rules, the bounds) is the host's to decide, so that it is logged.
//
// A file's body never enters the Application's memory whole: `get` resolves
// to a handle whose `body` is the ReadableStream the host feeds as it is
// read (`arrayBuffer()`, `bytes()`, `text()` and `json()` each read it to
// its end, once), and a put's body is a stream, a string, bytes, a Blob or
// null (an empty file), handed to the host as it is.

import { PlatformError } from "./errors.js";
import type {
  ConditionalReadOptions,
  FileBody,
  FileInfo,
  FileList,
  ListOptions,
  PutOptions,
  ReadOptions,
  ServeInit,
  Storage,
  StoredFile,
  UnservedFile,
} from "./types.js";
import { hasOwn } from "./values.js";
import type { OperationActor } from "./vocabulary.js";
import { fileOf as fileAnswer, infoOf as infoAnswer, listOf, unservedOf, type WireFile, type WireInfo } from "./wire.js";

const freeze = Object.freeze;

/** One host operation: its answer's `ok`, or the rejection, a `PlatformError`. */
export type Run = (operation: string, args: Record<string, unknown>) => Promise<unknown>;

/** The state of a stream the code may still read. */
function streamState(stream: ReadableStream): "locked" | "ended" | "readable" {
  if (stream.locked === true) return "locked";
  // The engine's own streams keep their state in `_state` (prelude.js).
  const state: unknown = Reflect.get(stream, "_state");
  return state === "closed" || state === "errored" ? "ended" : "readable";
}

/** A file's metadata as the SDK gives it. */
function infoOf(answered: WireInfo): FileInfo {
  return freeze({
    key: answered.key,
    size: answered.size,
    contentType: answered.contentType,
    lastModified: new Date(answered.lastModified),
    etag: answered.etag,
    httpEtag: `"${answered.etag}"`,
  });
}

/**
 * A file the host opened, its body the ReadableStream the host feeds as
 * the code reads it. Each of `arrayBuffer()`, `bytes()`, `text()` and
 * `json()` reads the stream to its end, so each can be used once, and
 * none after `body` itself was read: a second use rejects with a
 * TypeError, as a Response's does.
 */
function fileOf(answered: WireFile): StoredFile {
  const body = answered.body;
  const once = (): void => {
    if (used) {
      throw new TypeError("the file's body was already read: each of body, arrayBuffer(), bytes(), text() and json() can be used once");
    }
    const state = streamState(body);
    if (state === "locked") {
      throw new TypeError("the file's body is held by a reader of this code's own: release it before reading the file");
    }
    if (state === "ended") {
      throw new TypeError("the file's body was already read: each of body, arrayBuffer(), bytes(), text() and json() can be used once");
    }
    used = true;
  };
  let used = false;
  const drain = async (): Promise<Uint8Array<ArrayBuffer>> => {
    once();
    const reader = body.getReader();
    const parts: Uint8Array[] = [];
    for (;;) {
      const read = await reader.read();
      if (read.done) break;
      parts.push(read.value instanceof Uint8Array ? read.value : new Uint8Array(0));
    }
    const total = parts.reduce((n, part) => n + part.length, 0);
    const out = new Uint8Array(total);
    let at = 0;
    for (const part of parts) {
      out.set(part, at);
      at += part.length;
    }
    return out;
  };
  return freeze({
    key: answered.key,
    size: answered.size,
    contentType: answered.contentType,
    lastModified: new Date(answered.lastModified),
    etag: answered.etag,
    httpEtag: `"${answered.etag}"`,
    range: freeze({ offset: answered.range.offset, length: answered.range.length }),
    get bodyUsed() {
      return used || streamState(body) !== "readable";
    },
    body,
    async arrayBuffer() {
      return (await drain()).buffer;
    },
    async bytes() {
      return drain();
    },
    async text() {
      return new TextDecoder("utf-8").decode(await drain());
    },
    async json() {
      const parsed: unknown = JSON.parse(new TextDecoder("utf-8").decode(await drain()));
      return parsed;
    },
  });
}

function checkKey(key: unknown): asserts key is string {
  if (typeof key !== "string") throw new TypeError("a Storage key must be a string");
}

/**
 * Whether `body` is one of the kinds a put takes (CONTRACT.md, "Storage:
 * Through the SDK"): a ReadableStream that is neither locked nor already
 * read, a string, an ArrayBuffer, an ArrayBufferView, a Blob, or null (an
 * empty file). A Blob is read into bytes before the host is called.
 */
function bodyOf(body: FileBody): Exclude<FileBody, Blob> {
  if (body === null) return null;
  if (typeof body === "string") return body;
  if (body instanceof ArrayBuffer || ArrayBuffer.isView(body)) return body;
  if (typeof ReadableStream === "function" && body instanceof ReadableStream) {
    const state = streamState(body);
    if (state === "locked") {
      throw new TypeError("a put's body must be a stream nobody is reading: this one is locked to a reader");
    }
    if (state === "ended") {
      throw new TypeError("a put's body must be a stream that can still be read: this one has already been read");
    }
    return body;
  }
  throw new TypeError("a put's body must be a ReadableStream, a string, an ArrayBuffer, an ArrayBufferView, a Blob, or null (an empty file)");
}

const isPlainObject = (value: unknown): boolean => value !== null && typeof value === "object" && !Array.isArray(value);

const isHeaders = (value: unknown): value is Headers => typeof Headers === "function" && value instanceof Headers;

/** A member of `object` that is given (an own member that is not undefined). */
function given(object: unknown, name: string): unknown {
  return hasOwn(object, name) ? object[name] : undefined;
}

/** A whole non-negative integer a JavaScript number holds exactly. */
function exactCount(value: unknown, what: string): number {
  if (typeof value !== "number" || !Number.isSafeInteger(value) || value < 0) {
    throw new TypeError(`a get's range ${what} must be a whole non-negative safe integer`);
  }
  return value;
}

/**
 * A get's `range` as the raw interface takes it (CONTRACT.md, "Storage:
 * Reading part of a file"): none for a `Headers` with no `Range` header
 * (the whole file is read). The header's text goes to the host as it is.
 */
function rangeOf(range: unknown): Record<string, unknown> | undefined {
  if (isHeaders(range)) {
    const header = range.get("range");
    return header === null ? undefined : { header };
  }
  if (!isPlainObject(range) || range === null || typeof range !== "object") {
    throw new TypeError("a get's range must be { offset, length }, { suffix } or a Headers");
  }
  for (const name of Object.keys(range)) {
    if (name !== "offset" && name !== "length" && name !== "suffix" && given(range, name) !== undefined) {
      throw new TypeError(`a get's range has no member ${name}: it takes offset and length, or suffix`);
    }
  }
  const offset = given(range, "offset");
  const length = given(range, "length");
  const suffix = given(range, "suffix");
  if (suffix !== undefined) {
    if (offset !== undefined || length !== undefined) throw new TypeError("a get's range takes suffix, or offset and length, not both");
    return { suffix: exactCount(suffix, "suffix") };
  }
  if (offset === undefined && length === undefined) {
    throw new TypeError("a get's range must say an offset, a length or a suffix");
  }
  return {
    ...(offset === undefined ? {} : { offset: exactCount(offset, "offset") }),
    ...(length === undefined ? {} : { length: exactCount(length, "length") }),
  };
}

/** The whole seconds of `date`, as RFC 3339 in UTC (`2026-12-04T10:15:30Z`). */
function rfc3339(date: unknown, what: string): string {
  if (!(date instanceof Date) || Number.isNaN(date.getTime())) throw new TypeError(`a get's onlyIf ${what} must be a valid Date`);
  return new Date(Math.floor(date.getTime() / 1000) * 1000).toISOString().replace(".000Z", "Z");
}

/** The headers that make a condition, by the raw interface's names. */
const CONDITION_HEADERS: readonly (readonly [string, string])[] = [
  ["if_match", "if-match"],
  ["if_none_match", "if-none-match"],
  ["if_modified_since", "if-modified-since"],
  ["if_unmodified_since", "if-unmodified-since"],
  ["if_range", "if-range"],
];

/**
 * A get's `onlyIf` as the raw interface takes it: none for `Headers` with
 * no conditional header, or an object with none of the members. Header
 * texts go to the host as they are; the host reads them.
 */
function onlyIfOf(onlyIf: unknown): Record<string, unknown> | undefined {
  if (isHeaders(onlyIf)) {
    const headers: Record<string, string> = {};
    for (const [name, header] of CONDITION_HEADERS) {
      const text = onlyIf.get(header);
      if (text !== null) headers[name] = text;
    }
    return Object.keys(headers).length === 0 ? undefined : { headers };
  }
  if (!isPlainObject(onlyIf) || onlyIf === null || typeof onlyIf !== "object") {
    throw new TypeError("a get's onlyIf must be { etagMatches, etagDoesNotMatch, uploadedBefore, uploadedAfter } or a Headers");
  }
  for (const name of Object.keys(onlyIf)) {
    if (!["etagMatches", "etagDoesNotMatch", "uploadedBefore", "uploadedAfter"].includes(name) && given(onlyIf, name) !== undefined) {
      throw new TypeError(`a get's onlyIf has no member ${name}`);
    }
  }
  const out: Record<string, unknown> = {};
  for (const [member, wire] of [
    ["etagMatches", "etag_matches"],
    ["etagDoesNotMatch", "etag_does_not_match"],
  ] as const) {
    const value = given(onlyIf, member);
    if (value === undefined) continue;
    if (typeof value !== "string") throw new TypeError(`a get's onlyIf ${member} must be a string`);
    out[wire] = value;
  }
  for (const [member, wire] of [
    ["uploadedBefore", "uploaded_before"],
    ["uploadedAfter", "uploaded_after"],
  ] as const) {
    const value = given(onlyIf, member);
    if (value !== undefined) out[wire] = rfc3339(value, member);
  }
  return Object.keys(out).length === 0 ? undefined : out;
}

/** A get's options, checked: the arguments they add to the call. */
function readArguments(options: unknown): Record<string, unknown> {
  if (options === undefined) return {};
  if (!isPlainObject(options) || options === null || typeof options !== "object") {
    throw new TypeError("a get's options must be an object: { range, onlyIf }");
  }
  const args: Record<string, unknown> = {};
  const range = given(options, "range");
  const onlyIf = given(options, "onlyIf");
  const wireRange = range === undefined ? undefined : rangeOf(range);
  const wireOnlyIf = onlyIf === undefined ? undefined : onlyIfOf(onlyIf);
  if (wireRange !== undefined) args["range"] = wireRange;
  if (wireOnlyIf !== undefined) args["only_if"] = wireOnlyIf;
  return args;
}

/** The headers `serve` sets itself, which `init.headers` never replace. */
const SERVED_HEADERS = ["content-type", "content-length", "content-range", "accept-ranges", "etag", "last-modified", "allow"];

/** `init.headers` without the names `serve` sets. */
function extraHeaders(init: ServeInit | undefined): Headers {
  if (init === undefined) return new Headers();
  if (!isPlainObject(init)) {
    throw new TypeError("serve's init must be an object: { headers }");
  }
  let extra: Headers;
  try {
    extra = new Headers(init.headers);
  } catch {
    throw new TypeError("serve's init.headers must be HeadersInit: a Headers, a list of pairs or an object of strings");
  }
  for (const name of SERVED_HEADERS) extra.delete(name);
  return extra;
}

const TEXT = "text/plain; charset=utf-8";

/** A short text answer. */
function said(status: number, text: string, headers: Headers): Response {
  headers.set("content-type", TEXT);
  return new Response(text, { status, headers });
}

/**
 * The handle of a shared Resource or private files. `run(operation,
 * args)` makes one host operation and answers its `ok`, or rejects with
 * a `PlatformError`.
 */
export function storageHandle(scope: { resource: string; as: OperationActor } | { own: true; as: OperationActor }, run: Run): Storage {
  const target = (more: Record<string, unknown>): Record<string, unknown> => ({ ...scope, ...more });
  const head = async (key: string): Promise<FileInfo | null> => {
    checkKey(key);
    const answered = await run("storage.head", target({ key }));
    return answered === null ? null : infoOf(infoAnswer(answered));
  };
  /** One get; `taking` says whether the host read a range (a `206`) or the whole. */
  const read = async (key: string, options: unknown): Promise<{ file: StoredFile | UnservedFile | null; part: boolean }> => {
    checkKey(key);
    const args = readArguments(options);
    const answered = await run("storage.get", target({ key, ...args }));
    if (answered === null) return { file: null, part: false };
    const unserved = unservedOf(answered);
    if (unserved !== undefined) return { file: freeze({ ...infoOf(unserved), notServed: unserved.notServed }), part: false };
    const wire = fileAnswer(answered);
    return { file: fileOf(wire), part: wire.taking === "part" };
  };
  const serve = async (request: Request, key: string, init?: ServeInit): Promise<Response> => {
    if (typeof Request !== "function" || !(request instanceof Request)) throw new TypeError("serve's request must be a Request");
    checkKey(key);
    const extra = extraHeaders(init);
    const method = request.method;
    if (method !== "GET" && method !== "HEAD") {
      extra.set("allow", "GET, HEAD");
      return said(405, "method not allowed: GET and HEAD only\n", extra);
    }
    const headers = request.headers;
    const conditional = ["range", "if-match", "if-none-match", "if-modified-since", "if-unmodified-since", "if-range"].some((name) => headers.has(name));
    const described = (info: FileInfo, answer: Headers): void => {
      answer.set("content-type", info.contentType);
      answer.set("accept-ranges", "bytes");
      answer.set("etag", info.httpEtag);
      answer.set("last-modified", info.lastModified.toUTCString());
    };
    if (method === "HEAD" && !conditional) {
      const info = await head(key);
      if (info === null) return said(404, "not found\n", extra);
      described(info, extra);
      extra.set("content-length", String(info.size));
      return new Response(null, { status: 200, headers: extra });
    }
    let found: { file: StoredFile | UnservedFile | null; part: boolean };
    try {
      found = await read(key, { range: headers, onlyIf: headers });
    } catch (error) {
      if (PlatformError.is(error, "range-not-satisfiable")) {
        extra.set("content-range", `bytes */${error.detail.size}`);
        return new Response(null, { status: 416, headers: extra });
      }
      throw error;
    }
    const { file, part } = found;
    if (file === null) return said(404, "not found\n", extra);
    if (!("body" in file)) {
      if (file.notServed === "precondition-failed") return new Response(null, { status: 412, headers: extra });
      extra.set("accept-ranges", "bytes");
      extra.set("etag", file.httpEtag);
      extra.set("last-modified", file.lastModified.toUTCString());
      return new Response(null, { status: 304, headers: extra });
    }
    described(file, extra);
    extra.set("content-length", String(file.range.length));
    if (part) {
      extra.set("content-range", `bytes ${file.range.offset}-${file.range.offset + file.range.length - 1}/${file.size}`);
    }
    if (method === "HEAD") {
      // The body of a read that was made only for its answer is given up.
      file.body.cancel().catch(() => undefined);
      return new Response(null, { status: part ? 206 : 200, headers: extra });
    }
    return new Response(file.body, { status: part ? 206 : 200, headers: extra });
  };
  function get(key: string, options?: ReadOptions): Promise<StoredFile | null>;
  function get(key: string, options: ConditionalReadOptions): Promise<StoredFile | UnservedFile | null>;
  async function get(key: string, options?: ReadOptions | ConditionalReadOptions): Promise<StoredFile | UnservedFile | null> {
    return (await read(key, options)).file;
  }
  return freeze({
    head,
    get,
    serve,
    put(key: string, body: FileBody, options?: PutOptions) {
      checkKey(key);
      if (options !== undefined && !isPlainObject(options)) {
        throw new TypeError("a put's options must be an object: { contentType }");
      }
      const contentType = options?.contentType;
      if (contentType !== undefined && typeof contentType !== "string") {
        throw new TypeError("a put's contentType must be a string");
      }
      if (body === undefined) {
        throw new TypeError("a put's body must be given: a ReadableStream, a string, an ArrayBuffer, an ArrayBufferView, a Blob, or null (an empty file)");
      }
      // The call itself, made with the body as it is: a stream is the
      // put's from the call on — the platform's glue locks it as the call
      // is made — so this is not an `async` method: `put` returns the
      // promise with the stream already locked.
      const write = (given: unknown) => {
        const args = target({ key, body: given });
        if (contentType !== undefined) args["content_type"] = contentType;
        return run("storage.put", args).then((answered) => infoOf(infoAnswer(answered)));
      };
      if (typeof Blob === "function" && body instanceof Blob) {
        // A Blob is read into bytes first; there is nothing to lock.
        return body.arrayBuffer().then(write);
      }
      return write(bodyOf(body));
    },
    async delete(key: string) {
      checkKey(key);
      await run("storage.delete", target({ key }));
      return undefined;
    },
    async list(options?: ListOptions): Promise<FileList> {
      if (options !== undefined && !isPlainObject(options)) {
        throw new TypeError("a list's options must be an object: { prefix, delimiter, limit, cursor }");
      }
      const args = target({});
      const fields: [string, string][] = [
        ["prefix", "string"],
        ["delimiter", "string"],
        ["limit", "number"],
        ["cursor", "string"],
      ];
      for (const [field, type] of fields) {
        if (!hasOwn(options, field) || options[field] === undefined) continue;
        if (typeof options[field] !== type) throw new TypeError(`a list's ${field} must be a ${type}`);
        args[field] = options[field];
      }
      const answered = await run("storage.list", args);
      const page = listOf(answered);
      return freeze({
        files: freeze(page.files.map(infoOf)),
        folders: freeze([...page.folders]),
        cursor: page.cursor,
      });
    },
  });
}
