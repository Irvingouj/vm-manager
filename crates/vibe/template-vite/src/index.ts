import { defineApp } from "@vm/sdk";
import manifest from "../manifest.ts";

export default defineApp(manifest, {
  async fetch(request, ctx) {
    if (request.method === "GET" && new URL(request.url).pathname === "/api/hello") {
      return Response.json({ id: ctx.user().id });
    }
    return new Response("Not found", { status: 404 });
  },
});
