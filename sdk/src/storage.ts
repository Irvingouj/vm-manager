// A Storage Resource's handle (blackbox/CONTRACT.md, "Storage: Through the
// SDK"): each call is exactly one host operation (`storage.head`, `.get`,
// `.put`, `.delete`, `.list`) on `{ resource, as }`. Arguments of the wrong
// type are a TypeError and nothing is sent; everything else (the key's
// rules, the bounds) is the host's to decide, so that it is logged.
//
// A file's body never enters the Application's memory whole: `get` resolves
// to a handle whose `body` is the ReadableStream the host feeds as it is
// read (`arrayBuffer()`, `bytes()`, `text()` and `json()` each read it to
// its end, once), and a put's body is a stream, a string, bytes, a Blob or
// null (an empty file), handed to the host as it is.

import type { FileBody, FileInfo, FileList, ListOptions, PutOptions, StoredFile, Storage } from "./types.js";
import { hasOwn, isList, memberOf } from "./values.js";

const freeze = Object.freeze;

/** One host operation: its answer's `ok`, or the rejection `Refused` or `OperationFailed`. */
export type Run = (operation: string, args: Record<string, unknown>) => Promise<unknown>;

/** A file's metadata as the host answers it (blackbox/CONTRACT.md, "Storage"). */
interface WireInfo {
  readonly key: string;
  readonly size: number;
  readonly content_type: string;
  readonly last_modified: string;
}

/** A file the host opened: its metadata and the stream it feeds. */
interface WireFile extends WireInfo {
  readonly body: ReadableStream<Uint8Array>;
}

// BOUNDARY (counted in sdk/boundaries.json): the host's answers
// are untyped values whose shape blackbox/CONTRACT.md fixes; these two are the
// only places a Storage answer is given its type.
const wireInfo = (answered: unknown): WireInfo => answered as WireInfo;
const wireFile = (answered: unknown): WireFile => answered as WireFile;

/** The state of a stream the code may still read. */
function streamState(stream: ReadableStream): "locked" | "ended" | "readable" {
  if (stream.locked === true) return "locked";
  // The engine's own streams keep their state in `_state` (prelude.js).
  const state: unknown = Reflect.get(stream, "_state");
  return state === "closed" || state === "errored" ? "ended" : "readable";
}

/** A file's metadata as the SDK gives it. */
function infoOf(given: unknown): FileInfo {
  const answered = wireInfo(given);
  return freeze({
    key: answered.key,
    size: answered.size,
    contentType: answered.content_type,
    lastModified: new Date(answered.last_modified),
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
    contentType: answered.content_type,
    lastModified: new Date(answered.last_modified),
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
      return JSON.parse(new TextDecoder("utf-8").decode(await drain()));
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

/**
 * The handle of the Storage Resource `name`, as `as`. `run(operation,
 * args)` makes one host operation and answers its `ok`, or rejects with
 * `Refused` or `OperationFailed`.
 */
export function storageHandle(name: string, as: "user" | "application", run: Run): Storage {
  const target = (more: Record<string, unknown>): Record<string, unknown> => ({ resource: name, as, ...more });
  return freeze({
    async head(key: string) {
      checkKey(key);
      const answered = await run("storage.head", target({ key }));
      return answered === null || answered === undefined ? null : infoOf(answered);
    },
    async get(key: string) {
      checkKey(key);
      const answered = await run("storage.get", target({ key }));
      return answered === null || answered === undefined ? null : fileOf(wireFile(answered));
    },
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
        if (contentType !== undefined) args.content_type = contentType;
        return run("storage.put", args).then(infoOf);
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
      const files = memberOf(answered, "files");
      const folders = memberOf(answered, "folders");
      const cursor = memberOf(answered, "cursor");
      return freeze({
        files: freeze((isList(files) ? files : []).map(infoOf)),
        // BOUNDARY (counted): the host's folders are strings (CONTRACT.md, "Storage").
        folders: freeze(isList(folders) ? ([...folders] as string[]) : []),
        cursor: typeof cursor === "string" ? cursor : null,
      });
    },
  });
}
