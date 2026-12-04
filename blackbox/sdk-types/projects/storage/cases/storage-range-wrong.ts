// What the types refuse of a read by range and on a condition (CONTRACT.md,
// "Storage: Reading part of a file, and reading on a condition"): a range
// with no member, a member of the wrong type, an
// `onlyIf` that is no condition, an unserved file's body, `serve` without a
// request.
import { defineApp } from "@vm/sdk";
import manifest from "../manifest.ts";

export default defineApp(manifest, {
  async fetch(request, ctx) {
    const archive = ctx.user().storage("archive");
    // @expect TS2769
    await archive.get("a.m4a", { range: {} });
    // @expect TS2769
    await archive.get("a.m4a", { range: { offset: "1" } });
    // @expect TS2769
    await archive.get("a.m4a", { onlyIf: { etagMatches: 5 } });
    // @expect TS2769
    await archive.get("a.m4a", { onlyIf: { uploadedBefore: "2026-12-04" } });
    const file = await archive.get("a.m4a", { onlyIf: request.headers });
    // @expect TS2339 Property 'body' does not exist on type 'UnservedFile'
    if (file !== null && !("body" in file)) return new Response(file.body);
    // @expect TS2345
    await archive.serve("not a request", "a.m4a");
    // @expect TS2554
    await archive.serve(request);
    return new Response(null);
  },
});
