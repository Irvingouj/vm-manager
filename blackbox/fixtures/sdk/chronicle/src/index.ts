// The SDK fixture of reading the Change history (CONTRACT.md, "Reading the
// Change history"). Every route answers JSON that
// blackbox/tests/sdk_history_*.rs asserts on. Values are described as they
// were inside the Application (../../_helpers/index.ts), so a BigInt, a Date and a
// JSON string survive the trip.
//
// `?as=user|application` picks the handle of the own database (`user` by
// default). Routes (GET):
//
//   /tasks/put?as=&id=&v=       insert a row of `tasks` with variant `v`'s
//                               values; answers `row`, select() of it after
//   /tasks/set?as=&id=&v=       update it to variant `v`; answers `row`
//   /tasks/bump?as=&id=&n=      `n` updates of its title, one statement each
//   /tasks/rekey?as=&id=&to=    update its primary key; answers `row`
//   /tasks/drop?as=&id=         delete it; answers `row` (null)
//   /lines/put|set|drop?as=&order=&line=&item=
//   /events/put?as=&what=&n=    a row of the table without a primary key
//   /events/set?as=&what=&n=    update `n` of the rows with this `what`
//   /archive/put|set?as=&id=&body=
//   /reshaped/set?as=&id=&added=&after=
//   /history?as=&table=&key=&undefinedKey=&options=
//                               the one host operation of this route:
//                               history(table, key, options), `key` and
//                               `options` given as JSON (an option given
//                               as "<undefined>" is passed as undefined;
//                               `undefinedKey=1`
//                               passes `undefined` explicitly). Answers
//                               `changes`, each described, or `caught`
//   /history/full?as=&table=&key=&options=
//                               as /history, and each change also has
//                               `structure` described and `properties`,
//                               the names of the change's own properties
//                               (CONTRACT.md, "The Change history in the
//                               platform database: Through the SDK")
//   /shared/history?resource=   `history` from JavaScript (./hostile.js) on a shared
//                               database's handle
//   /forged?as=&op=insert|update|delete
//                               a write through ./forged.ts (vm.history
//                               declared by the Application)
//   /forged-vm?as=&op=select|delete&table=&column=
//                               a read or a delete through a table of vm the
//                               test names, declared by the Application
//   /exports                    the names @vm/sdk exports, those whose value
//                               is a Drizzle table, and the properties of
//                               each own handle that mention history
import * as vmSdk from "@vm/sdk";
import { defineApp } from "@vm/sdk";
import { Table, and, eq, is } from "drizzle-orm";
import { integer, pgTable, text } from "drizzle-orm/pg-core";
import manifest from "../manifest.ts";
import { incidents } from "../resources/devops/schema.ts";
import { notes as sharedNotes } from "../resources/ops/schema.ts";
import { archivedNotes, events, orderLines, recast, reshaped, tasks } from "./db/schema.ts";
import { amounts, archivedLabels, documents, instants, labels, tokens, vectors } from "./db/schema.ts";
import { describe, describeError, json } from "../../_helpers/index.ts";
import * as hostile from "./hostile.js";
import { forgedHistory, forgedVmTable } from "./forged.ts";

const noTags: string[] | null = null;

/** The values a row of `tasks` is given, by variant. */
const variants = {
  a: {
    title: "first title",
    dueAt: new Date("2026-01-02T03:04:05.678Z"),
    amount: "12345678901234567890.012345678901234567890",
    meta: { a: [1, "x", null], b: "123" },
    tags: ["a,b", 'q"uote', "back\\slash", "{brace}", ""],
    big: 9007199254740993n,
  },
  b: {
    title: "second title",
    dueAt: new Date("2027-06-30T23:59:59.001Z"),
    amount: "-0.000000000000000000001",
    meta: "123",
    tags: [],
    big: -9007199254740995n,
  },
  c: {
    title: "second title",
    dueAt: new Date("2028-02-29T12:00:00.000Z"),
    amount: "-0.000000000000000000001",
    meta: { k: null },
    tags: [],
    big: -9007199254740995n,
  },
  n: { title: "nulls", dueAt: null, amount: null, meta: null, tags: noTags, big: null },
};

type Variant = keyof typeof variants;

function variant(name: string | null): (typeof variants)[Variant] {
  if (name === "a" || name === "b" || name === "c" || name === "n") return variants[name];
  throw new Error(`no variant ${String(name)}`);
}

/** The tables `history` is asked about, by the name a test gives. */
const lookalike = pgTable("labels", { id: integer().primaryKey(), label: text() });
const tables = {
  tasks, lines: orderLines, events, archive: archivedNotes, reshaped, recast,
  amounts, documents, instants, tokens, vectors, labels, archivedLabels, incidents, lookalike,
} as const;

const tablesByName = new Map<string, unknown>(Object.entries(tables));

/** The table a test names, or undefined. */
const tableNamed = (name: string): unknown => tablesByName.get(name);

/** The property `name` of `value` when it is an object, as JavaScript reads it. */
function member(value: unknown, name: string): unknown {
  return typeof value === "object" && value !== null ? Reflect.get(value, name) : undefined;
}

/** The names of the own properties of `value` when it is an object, in order. */
function propertiesOf(value: unknown): string[] {
  return typeof value === "object" && value !== null ? Object.keys(value).sort() : [];
}

/**
 * The changes `history` answered, called from JavaScript (./hostile.js) and
 * so read here: a list of objects, or a TypeError.
 */
function changesOf(answer: unknown): readonly unknown[] {
  if (!Array.isArray(answer)) throw new TypeError("history did not answer a list");
  const changes: readonly unknown[] = answer;
  for (const change of changes) {
    if (typeof change !== "object" || change === null) throw new TypeError("history answered a change that is not an object");
  }
  return changes;
}

/** A change, each property described; `atMs` is `at`'s milliseconds since the epoch. */
function describeChange(change: unknown): Record<string, unknown> {
  const at = member(change, "at");
  return {
    id: describe(member(change, "id")),
    at: describe(at),
    atMs: at instanceof Date ? at.getTime() : null,
    kind: describe(member(change, "kind")),
    old: describe(member(change, "old")),
    new: describe(member(change, "new")),
    changed: describe(member(change, "changed")),
    userId: describe(member(change, "userId")),
    application: describe(member(change, "application")),
    actor: describe(member(change, "actor")),
    request: describe(member(change, "request")),
    migration: describe(member(change, "migration")),
  };
}

/**
 * Each property given as "<undefined>" in the options a test sent is made
 * present and `undefined` (JSON has no `undefined`).
 */
function markUndefined(options: unknown): void {
  if (typeof options !== "object" || options === null) return;
  for (const name of Object.keys(options)) {
    if (member(options, name) === "<undefined>") Reflect.set(options, name, undefined);
  }
}

/** The property names of `value` and its prototypes that mention history. */
function historyNames(value: object): string[] {
  const names = new Set<string>();
  for (let o: object | null = value; o !== null; o = Object.getPrototypeOf(o)) {
    for (const name of Object.getOwnPropertyNames(o)) if (/history/i.test(name)) names.add(name);
  }
  return [...names].sort();
}

function parsed(text: string | null): unknown {
  return text === null ? undefined : JSON.parse(text);
}

export default defineApp(manifest, {
  async fetch(request, ctx) {
    const url = new URL(request.url);
    const q = (name: string) => url.searchParams.get(name);
    const num = (name: string) => Number(q(name));
    const actor = q("as") === "application" ? "application" : "user";
    const own = () => (actor === "application" ? ctx.app().ownDb() : ctx.user().ownDb());
    const taskRow = async (id: number) => {
      const [row] = await own().select().from(tasks).where(eq(tasks.id, id));
      return { row: describe(row ?? null) };
    };

    switch (url.pathname) {
      case "/tasks/put": {
        await own().insert(tasks).values({ id: num("id"), ...variant(q("v")) });
        return json(await taskRow(num("id")));
      }
      case "/tasks/set": {
        await own().update(tasks).set(variant(q("v"))).where(eq(tasks.id, num("id")));
        return json(await taskRow(num("id")));
      }
      case "/tasks/bump": {
        for (let i = 0; i < num("n"); i += 1) {
          await own().update(tasks).set({ title: `bump ${i}` }).where(eq(tasks.id, num("id")));
        }
        return json(await taskRow(num("id")));
      }
      case "/tasks/rekey": {
        await own().update(tasks).set({ id: num("to") }).where(eq(tasks.id, num("id")));
        return json(await taskRow(num("to")));
      }
      case "/tasks/drop": {
        await own().delete(tasks).where(eq(tasks.id, num("id")));
        return json(await taskRow(num("id")));
      }

      case "/lines/put":
      case "/lines/set":
      case "/lines/drop": {
        const key = and(eq(orderLines.orderId, num("order")), eq(orderLines.line, num("line")));
        if (url.pathname === "/lines/put") {
          await own().insert(orderLines).values({ orderId: num("order"), line: num("line"), item: q("item") ?? "" });
        } else if (url.pathname === "/lines/set") {
          await own().update(orderLines).set({ item: q("item") ?? "" }).where(key);
        } else {
          await own().delete(orderLines).where(key);
        }
        const [row] = await own().select().from(orderLines).where(key);
        return json({ row: describe(row ?? null) });
      }

      case "/events/put": {
        await own().insert(events).values({ what: q("what") ?? "", n: num("n") });
        return json({ rows: describe(await own().select().from(events).where(eq(events.what, q("what") ?? ""))) });
      }
      case "/events/set": {
        await own().update(events).set({ n: num("n") }).where(eq(events.what, q("what") ?? ""));
        return json({ rows: describe(await own().select().from(events).where(eq(events.what, q("what") ?? ""))) });
      }

      case "/archive/put":
      case "/archive/set": {
        if (url.pathname === "/archive/put") {
          await own().insert(archivedNotes).values({ id: num("id"), body: q("body") ?? "" });
        } else {
          await own().update(archivedNotes).set({ body: q("body") ?? "" }).where(eq(archivedNotes.id, num("id")));
        }
        const [row] = await own().select().from(archivedNotes).where(eq(archivedNotes.id, num("id")));
        return json({ row: describe(row ?? null) });
      }

      case "/reshaped/set": {
        await own().update(reshaped).set({ added: q("added"), afterName: q("after") }).where(eq(reshaped.id, num("id")));
        const [row] = await own().select().from(reshaped).where(eq(reshaped.id, num("id")));
        return json({ row: describe(row ?? null) });
      }

      case "/first-label":
        // Unqualified SELECT proves which schema the runtime actually sees first.
        return json(await own().select().from(labels));
      case "/history": {
        const name = q("table") ?? "tasks";
        const table = tableNamed(name);
        if (table === undefined) return json({ error: `no table ${name}` }, 404);
        const instant = q("instant");
        const key = table === instants && instant !== null ? { id: new Date(instant) }
          : q("undefinedKey") === "1" ? undefined : parsed(q("key"));
        // JSON has no `undefined`: a property given as "<undefined>" is
        // passed as present and `undefined`.
        const options = parsed(q("options"));
        markUndefined(options);
        // The key and the options come from the test, so they are passed
        // from JavaScript (./hostile.js): the run-time checks are what is
        // asserted.
        const handle = own();
        try {
          const answer: unknown = await hostile.historyAsAsked(handle, table, key, options, q("undefinedKey") === "1");
          return json({ changes: changesOf(answer).map(describeChange), isArray: Array.isArray(answer) });
        } catch (error) {
          return json({ caught: describeError(error) });
        }
      }

      case "/history/full": {
        const name = q("table") ?? "tasks";
        const table = tableNamed(name);
        if (table === undefined) return json({ error: `no table ${name}` }, 404);
        const key = parsed(q("key"));
        const options = parsed(q("options"));
        // Passed from JavaScript, as on /history; `structure` is read off
        // the change as a property like any other.
        const handle = own();
        try {
          const answer: unknown = await hostile.historyAsAsked(handle, table, key, options, false);
          return json({
            changes: changesOf(answer).map((change) => ({
              ...describeChange(change),
              structure: describe(member(change, "structure")),
              properties: propertiesOf(change),
            })),
            isArray: Array.isArray(answer),
          });
        } catch (error) {
          return json({ caught: describeError(error) });
        }
      }

      case "/shared/history": {
        const handle = q("resource") === "devops" ? ctx.user().db("devops") : ctx.user().db("ops");
        const table = q("resource") === "devops" ? incidents : sharedNotes;
        try {
          // From JavaScript (./hostile.js): a shared database's handle has no `history`.
          const answer: unknown = await hostile.historyOnShared(handle, table);
          return json({ resolved: describe(answer) });
        } catch (error) {
          return json({ caught: describeError(error) });
        }
      }

      case "/forged": {
        const op = q("op");
        try {
          if (op === "insert") {
            await own().insert(forgedHistory).values({
              at: new Date(),
              schemaName: "public",
              tableName: "tasks",
              kind: "insert",
              key: { id: 1 },
              new: { id: 1, title: "forged" },
              userId: "mallory",
              application: "sdk-chronicle",
              actor: "user",
              request: "forged-request",
            });
          } else if (op === "update") {
            await own().update(forgedHistory).set({ userId: "mallory" }).where(eq(forgedHistory.tableName, "tasks"));
          } else {
            await own().delete(forgedHistory).where(eq(forgedHistory.tableName, "tasks"));
          }
          return json({ resolved: true });
        } catch (error) {
          return json({ caught: describeError(error) });
        }
      }

      case "/forged-vm": {
        const table = forgedVmTable(q("table") ?? "", q("column") ?? "");
        try {
          if (q("op") === "select") {
            await own().select().from(table);
          } else {
            await own().delete(table);
          }
          return json({ resolved: true });
        } catch (error) {
          return json({ caught: describeError(error) });
        }
      }

      case "/exports": {
        const entries = Object.entries({ ...vmSdk });
        return json({
          names: entries.map(([name]) => name).sort(),
          tables: entries.filter(([, value]) => is(value, Table)).map(([name]) => name),
          asUser: historyNames(ctx.user().ownDb()),
          asApplication: historyNames(ctx.app().ownDb()),
        });
      }

      default:
        return json({ error: `no route ${url.pathname}` }, 404);
    }
  },
});
