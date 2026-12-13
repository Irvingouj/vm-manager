import { defineApp } from "@vm/sdk";
import { pgTable, integer } from "drizzle-orm/pg-core";
import manifest from "../manifest.ts";

const incidents = pgTable("incidents", { id: integer("id") });

export default defineApp(manifest, {
  async fetch() {
    return Response.json({ route: "fetch" });
  },
  async job(_event, ctx) {
    await ctx.user().db("devops").select().from(incidents).limit(1);
  },
});
