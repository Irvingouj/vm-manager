// Reading part of a file and reading on a condition compile as the
// contract says (CONTRACT.md, "Storage: Reading part of a file, and reading
// on a condition"): `get` with no `onlyIf` is a `StoredFile | null` that
// carries its `range`; `get` with `onlyIf` is a
// `StoredFile | UnservedFile | null`; `etag` and `httpEtag` are on every
// `FileInfo`; `serve` is on a handle declared at `read` and answers a
// `Response`; `range-not-satisfiable` is a failure whose detail says the
// size.
import {
  defineApp,
  PlatformError,
  type ByteRange,
  type FileInfo,
  type ReadOnlyStorage,
  type ServeInit,
  type StorageOnlyIf,
  type StorageRange,
  type StoredFile,
  type UnservedFile,
} from "@vm/sdk";
import manifest from "../manifest.ts";

type Equal<A, B> = (<T>() => T extends A ? 1 : 2) extends <T>() => T extends B ? 1 : 2 ? true : false;
function same<A, B>(_proof: Equal<A, B>): void {}

const ranges: StorageRange[] = [{ offset: 10, length: 20 }, { offset: 10 }, { length: 20 }, { suffix: 500 }, new Headers()];
const conditions: StorageOnlyIf[] = [
  { etagMatches: "abc" },
  { etagDoesNotMatch: "abc", uploadedAfter: new Date() },
  { uploadedBefore: new Date() },
  new Headers(),
];
const init: ServeInit = { headers: { "cache-control": "no-store" } };

export default defineApp(manifest, {
  async fetch(request, ctx) {
    const archive = ctx.user().storage("archive");
    const files = ctx.user().storage("marketing");
    const readable: ReadOnlyStorage = files;
    void readable;

    const whole = await archive.get("a.m4a");
    same<typeof whole, StoredFile | null>(true);
    const part = await archive.get("a.m4a", { range: { offset: 0, length: 2 } });
    same<typeof part, StoredFile | null>(true);
    for (const range of ranges) await archive.get("a.m4a", { range });
    if (part) {
      same<typeof part.range, ByteRange>(true);
      same<typeof part.range.offset, number>(true);
      same<typeof part.range.length, number>(true);
      same<typeof part.etag, string>(true);
      same<typeof part.httpEtag, string>(true);
      const info: FileInfo = part;
      void info;
    }

    const byHeaders = await archive.get("a.m4a", { range: request.headers, onlyIf: request.headers });
    same<typeof byHeaders, StoredFile | UnservedFile | null>(true);
    const byMembers = await archive.get("a.m4a", { onlyIf: { etagMatches: "abc" } });
    same<typeof byMembers, StoredFile | UnservedFile | null>(true);
    for (const onlyIf of conditions) await archive.get("a.m4a", { onlyIf });
    if (byHeaders !== null) {
      if ("body" in byHeaders) {
        same<typeof byHeaders, StoredFile>(true);
        same<typeof byHeaders.range, ByteRange>(true);
      } else {
        same<typeof byHeaders, UnservedFile>(true);
        same<typeof byHeaders.notServed, "not-modified" | "precondition-failed">(true);
        same<typeof byHeaders.httpEtag, string>(true);
      }
    }

    const info = await archive.head("a.m4a");
    if (info) {
      same<typeof info.etag, string>(true);
      same<typeof info.httpEtag, string>(true);
    }
    const written = await files.put("b.m4a", "x");
    same<typeof written.etag, string>(true);

    // `serve` is on a handle declared at `read`, and on one at `write`.
    const served = await archive.serve(request, "a.m4a");
    same<typeof served, Response>(true);
    await archive.serve(request, "a.m4a", init);
    await files.serve(request, "a.m4a", { headers: new Headers() });

    try {
      await archive.get("a.m4a", { range: { offset: 5000 } });
    } catch (e) {
      if (PlatformError.is(e, "range-not-satisfiable")) {
        const size: number = e.detail.size;
        return new Response(null, { status: 416, headers: { "content-range": `bytes */${size}` } });
      }
      throw e;
    }
    return served;
  },
});
