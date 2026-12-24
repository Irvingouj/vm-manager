import { defineApp } from "@vm/sdk";
import manifest from "../manifest.ts";
import { incidents } from "../resources/devops/schema.ts";
import { notes } from "../src/db/schema.ts";

export default defineApp(manifest, {
  async fetch(_request, ctx) {
    await ctx.user().ownDb().history(notes, { id: 7 });
    await ctx.app().ownDb().history(notes, { id: 7 });
    // @expect TS2345
    await ctx.user().ownDb().history(incidents, { id: 7 });
    // @expect TS2345
    await ctx.app().ownDb().history(incidents, { id: 7 });
    return new Response("unreachable");
  },
});
