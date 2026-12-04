// Reads and writes files of Storage Resources through the SDK
// (blackbox/tests/storage_sdk.rs, storage_stream_get.rs,
// storage_stream_put.rs; CONTRACT.md "Storage: Through the SDK"). Every
// route answers JSON unless it says otherwise. `resource` is `marketing`
// (declared at write) unless `archive` is asked for. A file's body is the
// ReadableStream the host feeds: `bytes()`, `text()`, `json()` and
// `arrayBuffer()` each read it to its end, once.
//
//   POST /put?key=&type=&as=text|bytes|buffer|blob|dataview
//                                    the request's body put as that kind:
//                                    { info }
//   POST /upload?key=                the request's body put as it came:
//                                    put(key, request.body): { info }
//                                    (a request with no body: an empty file)
//   GET  /put-null?key=              put(key, null): { info }
//   POST /own-stream?key=&chunks=&chunkSize=&failAt=
//                                    a put of a stream the code makes:
//                                    { info } or { error }
//   GET  /own-stream-cancel?key=     a put of a stream the code then tries to
//                                    cancel: { locked, cancel, info }
//   GET  /get?key=                   { file: null | { info, isStream,
//                                    bodyUsedAfter, bytesB64 } } (the body
//                                    read with bytes())
//   GET  /get-text?key=              { text } (the body read with text())
//   GET  /readers?case=&key=         one reader once: { value }
//   GET  /read-twice?case=&key=      { first, second: { error } }
//   GET  /read-after-body?key=       the body read, then text(): { error }
//   GET  /body-used?key=             { before, after } around one read
//   GET  /copy?from=&to=             put(to, (await get(from)).body):
//                                    { info }
//   GET  /head?key=                  { info: null | <info> }
//   GET  /list?prefix=&delimiter=&limit=&cursor=
//                                    { files: [info], folders, cursor }
//   GET  /delete?key=                { result: typeof what it resolved to }
//   GET  /serve?key=                 the file's bytes with its content type,
//                                    or 404
//   GET  /caught?case=               what one call (most made from
//                                    JavaScript past the types, ./hostile.js)
//                                    rejected with: { error }
//   GET  /escape?case=refused|failed the rejection not caught
//   GET  /type-error?case=           a call with arguments of the wrong
//                                    type (from ./hostile.js): { error }
//   GET  /big?key=&size=             a put of `size` bytes of 7, then a get
//                                    of it read back: { put, got, same }
//   GET  /hostile                    every hostile key through the five
//                                    calls: { answers }
//   GET  /read?key=&range=&only-if=  (CONTRACT.md, "Storage: Reading part of
//                                    a file, and reading on a condition")
//                                    one get with options, the body read
//                                    with bytes(): { resolved: { kind: "null" }
//                                    | { kind: "file", info, range, bytesB64 }
//                                    | { kind: "unserved", info, notServed } }
//                                    or { error }. `range` is none (default),
//                                    explicit (`offset`, `length`, `suffix`),
//                                    request (the request's headers) or
//                                    header (a `Headers` of `range-text`);
//                                    `only-if` is none (default), explicit
//                                    (`etag-matches`, `etag-does-not-match`,
//                                    `uploaded-before`, `uploaded-after`, as
//                                    RFC 3339), request, or headers (a
//                                    `Headers` of each `h-<name>` given)
//   GET  /serve-it?key=&extra=       `serve(request, key, init)` of
//                                    `marketing`, or `archive` with
//                                    `resource=archive`; `extra` is
//                                    `<name>:<value>`, one header of `init`
//   GET  /serve-caught?key=          what `serve` resolved to (its status)
//                                    or rejected with: { resolved: <status> } | { error }
//   GET  /range-type-error?what=range|only-if|serve&case=
//                                    one call with arguments past the types
//                                    (./hostile.js): { error }
import {
  defineApp,
  PlatformError,
  type FileInfo,
  type FileList,
  type FileBody,
  type ReadOnlyStorage,
  type Storage,
  type StorageOnlyIf,
  type StorageRange,
  type StoredFile,
  type UnservedFile,
} from "@vm/sdk";
import { integer, pgTable } from "drizzle-orm/pg-core";
import manifest from "../manifest.ts";
import { describeError } from "../../_helpers/index.ts";
import * as hostile from "./hostile.js";

const anyTable = pgTable("anything", { id: integer("id") });

function describeInfo(info: FileInfo | null): unknown {
  if (info === null) return null;
  return {
    key: info.key,
    size: info.size,
    contentType: info.contentType,
    lastModified: info.lastModified instanceof Date ? info.lastModified.toISOString() : String(info.lastModified),
    isDate: info.lastModified instanceof Date,
    etag: info.etag,
    httpEtag: info.httpEtag,
  };
}

// The `range` of a read, by the query's words (see the route `/read`).
function rangeOf(q: URLSearchParams, request: Request): StorageRange | undefined {
  switch (q.get("range") ?? "none") {
    case "explicit": {
      const offset = q.get("offset");
      const length = q.get("length");
      const suffix = q.get("suffix");
      if (suffix !== null) return { suffix: Number(suffix) };
      if (offset !== null && length !== null) return { offset: Number(offset), length: Number(length) };
      if (offset !== null) return { offset: Number(offset) };
      return { length: Number(length) };
    }
    case "request":
      return request.headers;
    case "header":
      return new Headers({ range: q.get("range-text") ?? "" });
  }
  return undefined;
}

// The `onlyIf` of a read, by the query's words (see the route `/read`).
function onlyIfOf(q: URLSearchParams, request: Request): StorageOnlyIf | undefined {
  switch (q.get("only-if") ?? "none") {
    case "explicit": {
      const before = q.get("uploaded-before");
      const after = q.get("uploaded-after");
      const matches = q.get("etag-matches");
      const doesNot = q.get("etag-does-not-match");
      return {
        ...(matches !== null ? { etagMatches: matches } : {}),
        ...(doesNot !== null ? { etagDoesNotMatch: doesNot } : {}),
        ...(before !== null ? { uploadedBefore: new Date(before) } : {}),
        ...(after !== null ? { uploadedAfter: new Date(after) } : {}),
      };
    }
    case "request":
      return request.headers;
    case "headers": {
      const headers = new Headers();
      for (const [name, value] of q) if (name.startsWith("h-")) headers.set(name.slice(2), value);
      return headers;
    }
  }
  return undefined;
}

async function describeRead(file: StoredFile | UnservedFile | null): Promise<unknown> {
  if (file === null) return { kind: "null" };
  if ("body" in file) {
    return { kind: "file", info: describeInfo(file), range: file.range, bytesB64: base64(await file.bytes()) };
  }
  return { kind: "unserved", info: describeInfo(file), notServed: file.notServed };
}

const ALPHABET = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

// Standard base64 with padding, written out so as not to depend on `btoa`.
function base64(bytes: Uint8Array): string {
  let out = "";
  let i = 0;
  const at = (n: number): string => ALPHABET.charAt(n & 63);
  for (; i + 2 < bytes.length; i += 3) {
    const n = ((bytes[i] ?? 0) << 16) | ((bytes[i + 1] ?? 0) << 8) | (bytes[i + 2] ?? 0);
    out += at(n >> 18) + at(n >> 12) + at(n >> 6) + at(n);
  }
  const rest = bytes.length - i;
  if (rest === 1) {
    const n = (bytes[i] ?? 0) << 16;
    out += at(n >> 18) + at(n >> 12) + "==";
  } else if (rest === 2) {
    const n = ((bytes[i] ?? 0) << 16) | ((bytes[i + 1] ?? 0) << 8);
    out += at(n >> 18) + at(n >> 12) + at(n >> 6) + "=";
  }
  return out;
}

async function describeFile(file: StoredFile | null): Promise<unknown> {
  if (file === null) return null;
  const theBody = file.body;
  const isStream = typeof ReadableStream !== "undefined" && theBody instanceof ReadableStream;
  const bytes = await file.bytes();
  return {
    info: describeInfo(file),
    isStream,
    bodyUsedAfter: file.bodyUsed,
    bytesB64: base64(bytes),
  };
}

function describeList(list: FileList): unknown {
  return { files: list.files.map(describeInfo), folders: list.folders, cursor: list.cursor };
}

async function caught(run: () => Promise<unknown>): Promise<unknown> {
  try {
    const value = await run();
    return { resolved: value === undefined ? "undefined" : value };
  } catch (e) {
    return { error: describeError(e) };
  }
}

// The value a reader answered, as JSON, for a body of known content.
async function readerValue(file: StoredFile, which: string): Promise<unknown> {
  switch (which) {
    case "arrayBuffer": {
      const buffer = await file.arrayBuffer();
      return { byteLength: buffer.byteLength, b64: base64(new Uint8Array(buffer)) };
    }
    case "bytes": {
      const bytes = await file.bytes();
      return { length: bytes.length, b64: base64(bytes) };
    }
    case "text":
      return { text: await file.text() };
    case "json":
      return { value: await file.json() };
  }
  return { unknown: which };
}

// A stream the code makes, of `chunks` chunks of `chunkSize` bytes, that
// errors at `failAt` when given.
function madeStream(chunks: number, chunkSize: number, failAt: number): ReadableStream<Uint8Array> {
  let at = 0;
  return new ReadableStream({
    pull(controller) {
      if (at === failAt) {
        controller.error(new Error("the stream failed on purpose"));
        return;
      }
      if (at >= chunks) {
        controller.close();
        return;
      }
      controller.enqueue(new Uint8Array(chunkSize).fill(at & 0xff));
      at += 1;
    },
  });
}

const HOSTILE: Record<string, string> = {
  "dotdot-secret": "../secret",
  "absolute": "/etc/passwd",
  "dotdot": "..",
  "nul": "a\u0000b",
  "backslash": "..\\secret",
  "marker": ".vibe-resource",
  "not-nfc": "cafe\u0301",
};

export default defineApp(manifest, {
  async fetch(request, ctx) {
    const url = new URL(request.url);
    const q = (name: string): string | null => url.searchParams.get(name);
    const key = q("key") ?? "";
    const files: Storage = ctx.user().storage("marketing");
    const archive: ReadOnlyStorage = ctx.user().storage("archive");
    const reading: ReadOnlyStorage = q("resource") === "archive" ? archive : files;
    switch (url.pathname) {
      case "/put": {
        const bytes = new Uint8Array(await request.arrayBuffer());
        const as = q("as") ?? "bytes";
        let body: FileBody;
        if (as === "text") body = new TextDecoder().decode(bytes);
        else if (as === "buffer") body = bytes.slice().buffer;
        else if (as === "blob") body = new Blob([bytes]);
        else if (as === "dataview") body = new DataView(bytes.slice().buffer);
        else body = bytes;
        const type = q("type");
        const info = type === null ? await files.put(key, body) : await files.put(key, body, { contentType: type });
        return Response.json({ info: describeInfo(info) });
      }
      case "/upload": {
        // The request's body itself, unread: the host writes it to the file
        // as it arrives from the socket. A request with no body has a null
        // `body`, which is an empty file.
        const info = await files.put(key, request.body);
        return Response.json({ info: describeInfo(info) });
      }
      case "/put-null": {
        const info = await files.put(key, null);
        return Response.json({ info: describeInfo(info) });
      }
      case "/own-stream": {
        const chunks = Number(q("chunks") ?? 4);
        const chunkSize = Number(q("chunkSize") ?? 65536);
        const failAt = Number(q("failAt") ?? -1);
        return Response.json(await caught(async () => ({ info: describeInfo(await files.put(key, madeStream(chunks, chunkSize, failAt))) })));
      }
      case "/own-stream-cancel": {
        // The stream is the put's from the call on: locked, so the code
        // cannot cancel it, and the put goes on.
        const stream = madeStream(3, 1024, -1);
        const pending = files.put(key, stream);
        const locked = stream.locked;
        const cancel = await stream.cancel().then(
          () => ({ cancelled: true }),
          (e: unknown) => ({ isTypeError: e instanceof TypeError }),
        );
        return Response.json({ locked, cancel, info: describeInfo(await pending) });
      }
      case "/get":
        return Response.json({ file: await describeFile(await reading.get(key)) });
      case "/get-text": {
        const file = await reading.get(key);
        if (file === null) return Response.json({ file: null });
        return Response.json({ text: await file.text() });
      }
      case "/readers": {
        const file = await reading.get(key);
        if (file === null) return Response.json({ file: null });
        return Response.json({ value: await readerValue(file, q("case") ?? "bytes") });
      }
      case "/read-twice": {
        const file = await reading.get(key);
        if (file === null) return Response.json({ file: null });
        const first = await readerValue(file, q("case") ?? "bytes");
        const second = await caught(() => readerValue(file, q("case") ?? "bytes"));
        return Response.json({ first, second });
      }
      case "/read-after-body": {
        const file = await reading.get(key);
        if (file === null) return Response.json({ file: null });
        const reader = file.body.getReader();
        for (;;) {
          const { done } = await reader.read();
          if (done) break;
        }
        return Response.json(await caught(() => file.text()));
      }
      case "/body-used": {
        const file = await reading.get(key);
        if (file === null) return Response.json({ file: null });
        const before = file.bodyUsed;
        const reader = file.body.getReader();
        await reader.read();
        const after = file.bodyUsed;
        await reader.cancel();
        return Response.json({ before, after });
      }
      case "/copy": {
        const from = await reading.get(q("from") ?? "");
        if (from === null) return Response.json({ file: null });
        const info = await files.put(q("to") ?? "", from.body);
        return Response.json({ info: describeInfo(info) });
      }
      case "/head":
        return Response.json({ info: describeInfo(await reading.head(key)) });
      case "/list": {
        const limit = q("limit");
        const list = await reading.list({
          ...(q("prefix") !== null ? { prefix: q("prefix") ?? "" } : {}),
          ...(q("delimiter") === "/" ? { delimiter: "/" as const } : {}),
          ...(limit !== null ? { limit: Number(limit) } : {}),
          ...(q("cursor") !== null ? { cursor: q("cursor") ?? "" } : {}),
        });
        return Response.json(describeList(list));
      }
      case "/list-all":
        return Response.json(describeList(await reading.list()));
      case "/delete": {
        const result = await files.delete(key);
        return Response.json({ result: typeof result });
      }
      case "/serve": {
        const file = await reading.get(key);
        return file
          ? new Response(file.body, { headers: { "content-type": file.contentType } })
          : new Response("none", { status: 404 });
      }
      case "/caught": {
        // The calls the types refuse are made from JavaScript (./hostile.js).
        const user = ctx.user();
        const app = ctx.app();
        const cases: Record<string, () => Promise<unknown>> = {
          "put-through-read": () => hostile.putThroughRead(archive),
          "delete-through-read": () => hostile.deleteThroughRead(archive),
          "undeclared": () => hostile.headUndeclared(user),
          "declared-postgres": () => hostile.headDatabaseAsStorage(user),
          "db-on-storage": () => hostile.selectStorageAsDatabase(user, anyTable),
          "app-storage": () => hostile.headAsApplication(app),
          "invalid-key": () => files.get("../x"),
          "get": () => files.get(key),
          "put": () => files.put(key, "from caught"),
        };
        const run = cases[q("case") ?? ""];
        if (!run) return Response.json({ error: "no such case" }, { status: 404 });
        return Response.json(await caught(run));
      }
      case "/escape": {
        if (q("case") === "refused") await hostile.putThroughRead(archive);
        else await files.get("../x");
        return Response.json({ escaped: false });
      }
      case "/type-error": {
        // The calls the types refuse are made from JavaScript (./hostile.js).
        const locked = (): ReadableStream<Uint8Array> => {
          const stream = madeStream(1, 16, -1);
          stream.getReader();
          return stream;
        };
        const alreadyRead = async (): Promise<ReadableStream<Uint8Array>> => {
          const stream = madeStream(1, 16, -1);
          const reader = stream.getReader();
          for (;;) {
            const { done } = await reader.read();
            if (done) break;
          }
          reader.releaseLock();
          return stream;
        };
        const cases: Record<string, () => Promise<unknown>> = {
          "body-number": () => hostile.putNumber(files),
          "body-object": () => hostile.putObject(files),
          "body-missing": () => hostile.putNothing(files),
          "body-boolean": () => hostile.putBoolean(files),
          "body-locked-stream": () => files.put("x.txt", locked()),
          "body-read-stream": async () => files.put("x.txt", await alreadyRead()),
          "key-number": () => hostile.getNumber(files),
          "key-missing": () => hostile.headNothing(files),
          "delete-key-object": () => hostile.deleteObject(files),
          "put-options-number": () => hostile.putWithNumberOptions(files),
          "content-type-number": () => hostile.putWithNumberContentType(files),
          "list-options-string": () => hostile.listWithText(files),
          "list-prefix-number": () => hostile.listWithNumberPrefix(files),
        };
        const run = cases[q("case") ?? ""];
        if (!run) return Response.json({ error: "no such case" }, { status: 404 });
        return Response.json(await caught(run));
      }
      case "/big": {
        const size = Number(q("size"));
        const body = new Uint8Array(size).fill(7);
        const put = await files.put(key, body);
        const got = await files.get(key);
        let same = false;
        if (got !== null) {
          const bytes = await got.bytes();
          same = bytes.length === size && bytes.every((b) => b === 7);
        }
        return Response.json({ put: describeInfo(put), got: got === null ? null : describeInfo(got), same });
      }
      case "/read": {
        const range = rangeOf(url.searchParams, request);
        const onlyIf = onlyIfOf(url.searchParams, request);
        return Response.json(
          await caught(async () => {
            if (onlyIf !== undefined) {
              return describeRead(await reading.get(key, range === undefined ? { onlyIf } : { range, onlyIf }));
            }
            return describeRead(await reading.get(key, range === undefined ? {} : { range }));
          }),
        );
      }
      case "/serve-it": {
        const extra = q("extra");
        const at = extra === null ? -1 : extra.indexOf(":");
        const init = extra === null ? undefined : { headers: { [extra.slice(0, at)]: extra.slice(at + 1) } };
        return init === undefined ? reading.serve(request, key) : reading.serve(request, key, init);
      }
      case "/serve-caught": {
        const answer = await caught(async () => (await reading.serve(request, key)).status);
        return Response.json(answer);
      }
      case "/range-type-error": {
        // The calls the types refuse are made from JavaScript (./hostile.js).
        const name = q("case") ?? "";
        const what = q("what") ?? "range";
        if (what === "range") {
          const bad = hostile.badRange(name);
          if (!bad.known) return Response.json({ error: "no such case" }, { status: 404 });
          return Response.json(await caught(() => hostile.getWithRange(files, "x.txt", bad.value)));
        }
        if (what === "only-if") {
          const bad = hostile.badOnlyIf(name);
          if (!bad.known) return Response.json({ error: "no such case" }, { status: 404 });
          return Response.json(await caught(() => hostile.getWithOnlyIf(files, "x.txt", bad.value)));
        }
        const serveCases: Record<string, () => Promise<unknown>> = {
          "request-is-a-string": () => hostile.serveWith(files, "https://x/", "x.txt"),
          "request-is-missing": () => hostile.serveWith(files),
          "key-is-a-number": () => hostile.serveWith(files, request, 5),
          "key-is-missing": () => hostile.serveWith(files, request),
          "init-is-a-number": () => hostile.serveWith(files, request, "x.txt", 5),
          "init-headers-is-a-number": () => hostile.serveWith(files, request, "x.txt", { headers: 5 }),
        };
        const run = serveCases[name];
        if (!run) return Response.json({ error: "no such case" }, { status: 404 });
        return Response.json(await caught(run));
      }
      case "/hostile": {
        // Every key is a string, which the types take: the run-time checks
        // are what is asserted.
        const answers: Record<string, unknown> = {};
        for (const [label, key] of Object.entries(HOSTILE)) {
          answers[label] = {
            head: await caught(() => files.head(key)),
            get: await caught(() => files.get(key)),
            put: await caught(() => files.put(key, "planted")),
            delete: await caught(() => files.delete(key)),
            list: await caught(() => files.list({ prefix: key })),
          };
        }
        return Response.json({ answers });
      }
    }
    return Response.json({ error: "no such route" }, { status: 404 });
  },
});
