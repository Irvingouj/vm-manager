import { defineApp } from "@vm/sdk";
import { asc, eq, inArray } from "drizzle-orm";
import manifest from "../manifest.ts";
import { incidents } from "../resources/devops/schema.ts";
import { notes } from "./db/schema.ts";

/** The largest value Postgres's `int4` can hold: the type of `notes.id`, a `serial`. */
const NOTE_ID_MAX = 2147483647;

/** A JSON response with the given status. */
function json(value: unknown, status = 200): Response {
  return Response.json(value, { status });
}

/** Whether `value` is a JSON object (not null, not an array). */
function isObject(value: unknown): value is object {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

/** The member `name` of a value, or `undefined` when it is not an object. */
function member(value: unknown, name: string): unknown {
  return isObject(value) ? Reflect.get(value, name) : undefined;
}

/** The JSON text parsed, or `undefined` when it is not JSON. */
function parseJson(text: string): unknown {
  try {
    return JSON.parse(text);
  } catch {
    return undefined;
  }
}

/** A non-blank string body, or `null` when it is not one. */
function bodyOf(value: unknown): string | null {
  const body = member(value, "body");
  if (typeof body !== "string" || body.trim().length === 0) return null;
  return body;
}

/** A positive whole incident id, or `null` when it is not one. */
function incidentIdOf(value: unknown): number | null {
  const id = member(value, "incidentId");
  if (typeof id !== "number" || !Number.isInteger(id) || id <= 0) return null;
  return id;
}

/** A positive whole note id within `int4` from one path segment, or `null` when it is not one. */
function noteIdOf(segment: string): number | null {
  if (!/^[1-9][0-9]*$/.test(segment)) return null;
  const id = Number(segment);
  if (!Number.isSafeInteger(id) || id <= 0 || id > NOTE_ID_MAX) return null;
  return id;
}

/** A `404` JSON response for a missing or closed incident or note. */
function notFound(): Response {
  return json({ error: "not found" }, 404);
}

/** A `400` JSON response for malformed input. */
function badRequest(): Response {
  return json({ error: "invalid request" }, 400);
}

export default defineApp(manifest, {
  async fetch(request, ctx) {
    const url = new URL(request.url);
    const path = url.pathname;
    const user = ctx.user();
    const devops = user.db("devops");
    const own = user.ownDb();

    // Every route first checks the signed-in User's access to `devops`: a
    // User whose Groups hold no Grant gets the SDK's 403 `no-grant` before
    // any input is read or any note is disclosed or written.
    const openIncidents = await devops
      .select({ id: incidents.id, title: incidents.title })
      .from(incidents)
      .where(eq(incidents.open, true))
      .orderBy(asc(incidents.id));

    const openIds = new Set(openIncidents.map((incident) => incident.id));

    // The note both note routes may show or change: it exists and belongs to
    // an open incident. A missing note or one of a closed incident is absent.
    const visibleNoteOf = async (noteId: number) => {
      const [note] = await own
        .select({ id: notes.id, incidentId: notes.incidentId })
        .from(notes)
        .where(eq(notes.id, noteId));
      if (note === undefined || !openIds.has(note.incidentId)) return undefined;
      return note;
    };

    if (request.method === "GET" && (path === "/" || path === "/incidents")) {
      const notesByIncident = new Map<number, { id: number; body: string }[]>();
      if (openIds.size > 0) {
        const rows = await own
          .select({ id: notes.id, incidentId: notes.incidentId, body: notes.body })
          .from(notes)
          .where(inArray(notes.incidentId, [...openIds]))
          .orderBy(asc(notes.id));
        for (const row of rows) {
          const bucket = notesByIncident.get(row.incidentId);
          const note = { id: row.id, body: row.body };
          if (bucket === undefined) {
            notesByIncident.set(row.incidentId, [note]);
          } else {
            bucket.push(note);
          }
        }
      }
      const listed = openIncidents.map((incident) => ({
        id: incident.id,
        title: incident.title,
        notes: notesByIncident.get(incident.id) ?? [],
      }));
      return json({ incidents: listed });
    }

    if (request.method === "POST" && path === "/notes") {
      const parsed = parseJson(await request.text());
      const incidentId = incidentIdOf(parsed);
      const body = bodyOf(parsed);
      if (incidentId === null || body === null) return badRequest();
      if (!openIds.has(incidentId)) return notFound();
      const [created] = await own
        .insert(notes)
        .values({ incidentId, body })
        .returning({ id: notes.id, body: notes.body });
      if (created === undefined) return json({ error: "note not created" }, 500);
      return json(created, 201);
    }

    if (request.method === "POST" && path.startsWith("/notes/")) {
      const rest = path.slice("/notes/".length);
      if (rest.length === 0 || rest.includes("/")) return notFound();
      const noteId = noteIdOf(rest);
      const parsed = parseJson(await request.text());
      const body = bodyOf(parsed);
      if (body === null) return badRequest();
      if (noteId === null) return notFound();
      if ((await visibleNoteOf(noteId)) === undefined) return notFound();
      const [updated] = await own
        .update(notes)
        .set({ body })
        .where(eq(notes.id, noteId))
        .returning({ id: notes.id, body: notes.body });
      if (updated === undefined) return notFound();
      return json(updated, 200);
    }

    const historyMatch = /^\/notes\/([^/]+)\/history$/.exec(path);
    if (request.method === "GET" && historyMatch !== null) {
      const segment = historyMatch[1];
      const noteId = segment === undefined ? null : noteIdOf(segment);
      if (noteId === null) return notFound();
      if ((await visibleNoteOf(noteId)) === undefined) return notFound();
      const changes = await own.history(notes, { id: noteId });
      return json(changes);
    }

    return notFound();
  },
});
