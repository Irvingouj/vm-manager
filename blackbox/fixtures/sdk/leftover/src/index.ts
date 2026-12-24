import { defineApp } from "@vm/sdk";
import manifest from "../manifest.ts";
import { notes } from "./db/schema.ts";

export default defineApp(manifest, {
  async fetch(request, ctx) {
    if (new URL(request.url).pathname !== "/now") return new Response(null, { status: 404 });
    const user = await ctx.user().ownDb().select().from(notes);
    const application = await ctx.app().ownDb().select().from(notes);
    return Response.json({
      asUser: { ran: true, rows: user.length },
      asApplication: { ran: true, rows: application.length },
    });
  },
});
