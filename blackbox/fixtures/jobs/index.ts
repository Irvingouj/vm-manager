import { defineApp } from "@vm/sdk";
import { eq, sql } from "drizzle-orm";
import { pgTable, serial, text, timestamp } from "drizzle-orm/pg-core";
import manifest from "../manifest.ts";

const attempts = pgTable("attempts", {
  seq: serial("seq").primaryKey(),
  observation: text("observation").notNull(),
  attached: text("attached").notNull(),
  finished: timestamp("finished", { withTimezone: true }),
});

let calls = 0;

export default defineApp(manifest, {
  async fetch(request, ctx) {
    calls++;
    const path = new URL(request.url).pathname;
    const user = ctx.user();
    try {
      if (path === "/undeclared") {
        // @ts-expect-error An undeclared name must fail both here and at the host.
        await user.enqueue("missing", null);
        return Response.json({ accepted: true });
      }
      if (path === "/enqueue" || path === "/retry" || path === "/slow") {
        const payload = request.method === "POST" ? JSON.parse(await request.text()) : null;
        const name = path === "/retry" ? "retry" : path === "/slow" ? "slow" : "transcribe";
        const id: string = await user.enqueue(name, payload);
        return Response.json({ id });
      }
    } catch (error) {
      return Response.json({ refused: String(error) }, { status: 403 });
    }
    return Response.json({ route: "fetch", user: user.id });
  },

  async job(event, ctx) {
    const id: string = event.id;
    const attempt: number = event.attempt;
    const scheduledAt: string = event.scheduledAt;
    const user = ctx.user();
    const db = user.ownDb();
    const observation = JSON.stringify({
      id, attempt, scheduledAt, name: event.name, calls: ++calls,
      user: user.id, groups: user.groups,
      // Verify delivery without copying a private payload to Change history.
      size: JSON.stringify(event.payload).length,
      key: (event.payload as { key?: string } | null)?.key ?? null,
    });
    const [row] = await db.insert(attempts).values({
      observation,
      attached: sql`(select to_jsonb(i)::text from vm.identity() i)`,
    }).returning({ seq: attempts.seq });
    if (!row) throw new Error("missing observation");
    if (event.name === "fail" && attempt === 3 &&
        (event.payload as { key?: string } | null)?.key === "hold-third") {
      await new Promise<void>((resolve) => setTimeout(resolve, 2400));
    }
    if (event.name === "fail" || (event.name === "retry" && attempt === 1)) {
      throw new Error("internal-failure-marker " + JSON.stringify(event.payload));
    }
    if (event.name === "recurse") {
      // Force the call even if a job's type omits enqueue. One child at
      // most while red: digest never enqueues anything.
      try {
        await (user as unknown as { enqueue(name: string, payload: null): Promise<string> })
          .enqueue("digest", null);
      } catch {
        return;
      }
      throw new Error("accepted recursive work");
    }
    if (event.name === "slow") {
      const hold = attempt === 1 && (event.payload as { key?: string } | null)?.key === "hold-heartbeat";
      await new Promise<void>((resolve) => setTimeout(resolve, hold ? 8000 : 2400));
      await db.update(attempts).set({ finished: sql`clock_timestamp()` })
        .where(eq(attempts.seq, row.seq));
    }
  },
});
