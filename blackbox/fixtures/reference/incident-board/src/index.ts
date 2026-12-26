import { type Change, defineApp, type OwnDatabase } from "@vm/sdk";
import { asc, eq, inArray } from "drizzle-orm";
import manifest from "../manifest.ts";
import { incidents } from "../resources/devops/schema.ts";
import { notes } from "./db/schema.ts";

/** The largest value Postgres's `int4` can hold: the type of `notes.id`, a `serial`. */
const NOTE_ID_MAX = 2147483647;

/** The page's demo limit on notes across the whole board, plus one row read to detect omission. */
const PAGE_NOTE_LIMIT = 100;
const PAGE_NOTE_QUERY_LIMIT = PAGE_NOTE_LIMIT + 1;

/** The page's demo limit on history changes per note, plus one change read to detect truncation. */
const NOTE_HISTORY_LIMIT = 10;
const NOTE_HISTORY_QUERY_LIMIT = NOTE_HISTORY_LIMIT + 1;

/** The form fields both board form routes parse; any one given twice is malformed. */
const FORM_NOTE_FIELDS = ["incidentId", "body"] as const;

/** One note as the JSON routes return it and the board reads it. */
type NoteRow = { id: number; body: string };

/** One note on the rendered board with its bounded newest history. */
type BoardNote = NoteRow & {
  readonly changes: readonly Change<typeof notes>[];
  readonly historyOmitted: boolean;
};

/** One incident on the rendered board. */
type BoardIncident = {
  readonly id: number;
  readonly title: string;
  readonly notes: readonly BoardNote[];
};

/** The page's styles: one small palette that follows the system's light or dark scheme. */
const PAGE_STYLE = `
:root {
  color-scheme: light dark;
  --bg: light-dark(#f4f6f8, #101419);
  --card: light-dark(#ffffff, #181e25);
  --field: light-dark(#ffffff, #11161b);
  --text: light-dark(#17202a, #e9eef4);
  --muted: light-dark(#4a5563, #b4c0cf);
  --border: light-dark(#c4ccd6, #3b4652);
  --control-border: light-dark(#6b7785, #8796a8);
  --primary: light-dark(#0b57a4, #8ec5ff);
  --on-primary: light-dark(#ffffff, #08213c);
  --focus: light-dark(#0b57a4, #8ec5ff);
}
* { box-sizing: border-box; }
body {
  margin: 0;
  background: var(--bg);
  color: var(--text);
  font: 1rem/1.5 system-ui, -apple-system, "Segoe UI", sans-serif;
}
main { max-width: 40rem; margin: 0 auto; padding: 1.5rem 1rem 3rem; }
h1 { margin: 0 0 .25rem; font-size: 1.75rem; line-height: 1.2; }
.lede { margin: 0 0 1.5rem; color: var(--muted); }
section[data-vm-incident] {
  margin-block: 1rem;
  padding: 1rem;
  background: var(--card);
  border: 1px solid var(--border);
  border-radius: 12px;
  min-width: 0;
}
h2 { margin: 0; font-size: 1.25rem; line-height: 1.3; overflow-wrap: anywhere; }
article[data-vm-note] {
  margin-block-start: 1rem;
  padding-block-start: 1rem;
  border-block-start: 1px solid var(--border);
  min-width: 0;
}
p { margin: .5rem 0; overflow-wrap: anywhere; }
.body { white-space: pre-wrap; overflow-wrap: anywhere; }
.meta, .empty { margin-inline: 0; color: var(--muted); font-size: .9375rem; }
details { margin-block: .75rem; }
summary {
  min-height: 24px;
  padding-block: .25rem;
  cursor: pointer;
  font-weight: 600;
}
.history { margin: .5rem 0 0; padding: 0; list-style: none; display: grid; gap: .75rem; }
.history li {
  padding-inline-start: .75rem;
  border-inline-start: 3px solid var(--border);
  min-width: 0;
}
.change-meta { margin: 0 0 .25rem; }
.change-body { margin: 0; display: grid; gap: .25rem; }
.change-body dt { color: var(--muted); font-size: .875rem; font-weight: 600; }
.change-body dd { margin: 0; }
form { margin-block-start: 1rem; display: grid; gap: .75rem; }
label { font-weight: 600; }
textarea {
  display: block;
  width: 100%;
  min-height: 5.5rem;
  padding: .5rem .625rem;
  color: inherit;
  background: var(--field);
  border: 1px solid var(--control-border);
  border-radius: 8px;
  font: inherit;
  resize: vertical;
}
button {
  justify-self: start;
  min-height: 44px;
  padding: .5rem 1rem;
  border: 1px solid transparent;
  border-radius: 8px;
  font: inherit;
  font-weight: 600;
  cursor: pointer;
}
button.primary { background: var(--primary); color: var(--on-primary); }
button.secondary { background: var(--card); color: var(--text); border-color: var(--control-border); }
button:focus-visible, textarea:focus-visible, summary:focus-visible, a:focus-visible {
  outline: 3px solid var(--focus);
  outline-offset: 2px;
}
a { color: var(--primary); text-underline-offset: 2px; }
.notice { padding: .75rem; border: 1px solid var(--control-border); border-radius: 8px; }
`;

/** A JSON response with the given status. */
function json(value: unknown, status = 200): Response {
  return Response.json(value, { status });
}

/** An HTML response with the given status. */
function html(value: string, status = 200): Response {
  return new Response(value, {
    status,
    headers: { "content-type": "text/html; charset=utf-8" },
  });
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

/** Which surface supplied a note's fields: a JSON body or form fields. */
type NoteSource = "json" | "form";

/** One validated note to create. */
type NoteInput = { incidentId: number; body: string };

/** A non-blank string body, or `null` when it is not one. */
function bodyOf(value: unknown): string | null {
  const body = member(value, "body");
  if (typeof body !== "string" || body.trim().length === 0) return null;
  return body;
}

/** A positive whole incident id from JSON or a form field, or `null` when it is not one. */
function incidentIdOf(value: unknown, source: NoteSource): number | null {
  const id = member(value, "incidentId");
  if (source === "form") {
    if (typeof id !== "string" || !/^[1-9][0-9]*$/.test(id)) return null;
    const parsed = Number(id);
    if (!Number.isSafeInteger(parsed) || parsed <= 0) return null;
    return parsed;
  }
  if (typeof id !== "number" || !Number.isInteger(id) || id <= 0) return null;
  return id;
}

/** The validated fields to create a note, or `null` when any is malformed. */
function noteInputOf(value: unknown, source: NoteSource): NoteInput | null {
  const incidentId = incidentIdOf(value, source);
  const body = bodyOf(value);
  if (incidentId === null || body === null) return null;
  return { incidentId, body };
}

/** A form's named fields parsed strictly, refusing a field named more than once. */
function formFieldsOf(
  text: string,
  names: readonly string[],
): { readonly fields: Readonly<Record<string, string>>; readonly duplicate: string | null } {
  const params = new URLSearchParams(text);
  const fields: Record<string, string> = {};
  let duplicate: string | null = null;
  for (const name of names) {
    const values = params.getAll(name);
    if (values.length > 1) {
      if (duplicate === null) duplicate = name;
    } else {
      const only = values[0];
      if (only !== undefined) fields[name] = only;
    }
  }
  return { fields, duplicate };
}

/** A positive whole note id within `int4` from one path segment, or `null` when it is not one. */
function noteIdOf(segment: string): number | null {
  if (!/^[1-9][0-9]*$/.test(segment)) return null;
  const id = Number(segment);
  if (!Number.isSafeInteger(id) || id <= 0 || id > NOTE_ID_MAX) return null;
  return id;
}

/** Whether the request asks for the HTML page rather than JSON. */
function wantsHtml(request: Request): boolean {
  const accept = request.headers.get("accept");
  if (accept === null) return false;
  return accept.split(",").some((part) => {
    const [type = "", ...params] = part.trim().toLowerCase().split(";");
    if (type.trim() !== "text/html") return false;
    const quality = params.find((param) => param.trim().startsWith("q="));
    return quality === undefined || Number(quality.trim().slice(2)) > 0;
  });
}

/** Text escaped for HTML text and double-quoted attributes. */
function escapeHtml(text: string): string {
  return text
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;");
}

/** One complete HTML page with the given heading and content. */
function pageHtml(heading: string, content: string): string {
  return `<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>${escapeHtml(heading)}</title>
<style>${PAGE_STYLE}</style>
</head>
<body>
<main>
<h1>${escapeHtml(heading)}</h1>
${content}
</main>
</body>
</html>`;
}

/** A `404` JSON response for a missing or closed incident or note. */
function notFound(): Response {
  return json({ error: "not found" }, 404);
}

/** A `400` JSON response for malformed input. */
function badRequest(): Response {
  return json({ error: "invalid request" }, 400);
}

/** A page refusal for a board form that wrote nothing. */
function boardError(status: number, message: string): Response {
  return html(
    pageHtml(
      "Note not saved",
      `<p class="notice" role="alert">${escapeHtml(message)}</p>
<p><a href="/">Return to the incident board</a></p>`,
    ),
    status,
  );
}

/** A `303` back to the board after a successful form write. */
function redirectToBoard(): Response {
  return new Response(null, {
    status: 303,
    headers: { location: "/" },
  });
}

/** The note `noteId` when it exists and belongs to an open incident. */
async function visibleNoteOf(
  own: OwnDatabase,
  openIncidentIds: ReadonlySet<number>,
  noteId: number,
): Promise<{ id: number; incidentId: number } | undefined> {
  const [note] = await own
    .select({ id: notes.id, incidentId: notes.incidentId })
    .from(notes)
    .where(eq(notes.id, noteId));
  if (note === undefined || !openIncidentIds.has(note.incidentId)) return undefined;
  return note;
}

/** The outcome of creating a note for the JSON and form surfaces. */
type CreateNoteResult =
  | { readonly kind: "created"; readonly note: NoteRow }
  | { readonly kind: "incident-not-open" }
  | { readonly kind: "not-created" };

/** Create a note on an open incident, shared by the JSON and form routes. */
async function createNote(
  own: OwnDatabase,
  openIncidentIds: ReadonlySet<number>,
  input: NoteInput,
): Promise<CreateNoteResult> {
  if (!openIncidentIds.has(input.incidentId)) return { kind: "incident-not-open" };
  const [created] = await own
    .insert(notes)
    .values({ incidentId: input.incidentId, body: input.body })
    .returning({ id: notes.id, body: notes.body });
  if (created === undefined) return { kind: "not-created" };
  return { kind: "created", note: created };
}

/** The outcome of updating a note for the JSON and form surfaces. */
type UpdateNoteResult =
  | { readonly kind: "updated"; readonly note: NoteRow }
  | { readonly kind: "unavailable" };

/** Update a visible note's body, shared by the JSON and form routes. */
async function updateNote(
  own: OwnDatabase,
  openIncidentIds: ReadonlySet<number>,
  noteId: number,
  body: string,
): Promise<UpdateNoteResult> {
  if ((await visibleNoteOf(own, openIncidentIds, noteId)) === undefined) {
    return { kind: "unavailable" };
  }
  const [updated] = await own
    .update(notes)
    .set({ body })
    .where(eq(notes.id, noteId))
    .returning({ id: notes.id, body: notes.body });
  if (updated === undefined) return { kind: "unavailable" };
  return { kind: "updated", note: updated };
}

/** The board's notes in incident then note order, bounded before any history read. */
async function boardOf(
  own: OwnDatabase,
  openIncidents: readonly { readonly id: number; readonly title: string }[],
  openIncidentIds: ReadonlySet<number>,
): Promise<{ readonly incidents: readonly BoardIncident[]; readonly notesOmitted: boolean }> {
  const notesByIncident = new Map<number, NoteRow[]>();
  let notesOmitted = false;
  if (openIncidentIds.size > 0) {
    const rows = await own
      .select({ id: notes.id, incidentId: notes.incidentId, body: notes.body })
      .from(notes)
      .where(inArray(notes.incidentId, [...openIncidentIds]))
      .orderBy(asc(notes.incidentId), asc(notes.id))
      .limit(PAGE_NOTE_QUERY_LIMIT);
    notesOmitted = rows.length > PAGE_NOTE_LIMIT;
    for (const row of rows.slice(0, PAGE_NOTE_LIMIT)) {
      const bucket = notesByIncident.get(row.incidentId);
      const note: NoteRow = { id: row.id, body: row.body };
      if (bucket === undefined) {
        notesByIncident.set(row.incidentId, [note]);
      } else {
        bucket.push(note);
      }
    }
  }
  const incidents: BoardIncident[] = [];
  for (const incident of openIncidents) {
    const incidentNotes: BoardNote[] = [];
    for (const note of notesByIncident.get(incident.id) ?? []) {
      const changes = await own.history(
        notes,
        { id: note.id },
        { limit: NOTE_HISTORY_QUERY_LIMIT },
      );
      incidentNotes.push({
        ...note,
        changes: changes.slice(0, NOTE_HISTORY_LIMIT),
        historyOmitted: changes.length > NOTE_HISTORY_LIMIT,
      });
    }
    incidents.push({ id: incident.id, title: incident.title, notes: incidentNotes });
  }
  return { incidents, notesOmitted };
}

/** The note's old or new body from one history row, or `null` when absent. */
function changeBody(row: unknown): string | null {
  const body = member(row, "body");
  return typeof body === "string" ? body : null;
}

/** The note's author only when its newest change is a row change matching the current note. */
function authorOf(note: NoteRow, changes: readonly Change<typeof notes>[]): string {
  const newest = changes[0];
  if (newest === undefined || newest.kind === "structure" || newest.new === null) return "Unknown";
  if (newest.new.id !== note.id || newest.new.body !== note.body) return "Unknown";
  return newest.userId;
}

/** One change in a note's history, escaped for the page. */
function renderChange(change: Change<typeof notes>): string {
  const before = changeBody(change.old);
  const after = changeBody(change.new);
  return `<li>
<p class="change-meta"><strong>${escapeHtml(change.kind)}</strong> by ${escapeHtml(change.userId)}</p>
<dl class="change-body">
<div><dt>Before</dt><dd class="body">${before === null ? "No earlier body" : escapeHtml(before)}</dd></div>
<div><dt>After</dt><dd class="body">${after === null ? "No later body" : escapeHtml(after)}</dd></div>
</dl>
</li>`;
}

/** One note as an article: body, author, history and its prefilled edit form. */
function renderNote(note: BoardNote): string {
  const author = authorOf(note, note.changes);
  const fieldId = `edit-note-body-${note.id}`;
  const history =
    note.changes.length === 0
      ? `<p class="empty">No changes recorded.</p>`
      : `<ol class="history">${note.changes.map(renderChange).join("")}</ol>`;
  const truncation = note.historyOmitted
    ? `\n<p class="empty">Showing the ${NOTE_HISTORY_LIMIT} newest changes only; older changes are omitted and not shown.</p>`
    : "";
  return `<article data-vm-note="${note.id}">
<p class="body">${escapeHtml(note.body)}</p>
<p class="meta">Last changed by <span data-vm-note-author>${escapeHtml(author)}</span></p>
<details data-vm-history>
<summary>History (${note.changes.length})</summary>
${history}${truncation}
</details>
<form data-vm-form="edit-note" method="post" action="/board/notes/${note.id}">
<label for="${fieldId}">Edit note</label>
<textarea id="${fieldId}" name="body" rows="3" required>
${escapeHtml(note.body)}</textarea>
<button type="submit" class="secondary">Save note</button>
</form>
</article>`;
}

/** One incident as a section with its notes and add-note form. */
function renderIncident(incident: BoardIncident, notesOmitted: boolean): string {
  const headingId = `incident-title-${incident.id}`;
  const notes =
    incident.notes.length === 0
      ? notesOmitted
        ? `<p class="empty">No notes are shown for this incident.</p>`
        : `<p class="empty">No notes yet. Add the first note below.</p>`
      : incident.notes.map((note) => renderNote(note)).join("");
  const fieldId = `add-note-body-${incident.id}`;
  return `<section data-vm-incident="${incident.id}" aria-labelledby="${headingId}">
<h2 id="${headingId}">${escapeHtml(incident.title)}</h2>
${notes}
<form data-vm-form="add-note" method="post" action="/board/notes">
<input type="hidden" name="incidentId" value="${incident.id}">
<label for="${fieldId}">New note</label>
<textarea id="${fieldId}" name="body" rows="3" required></textarea>
<button type="submit" class="primary">Add note</button>
</form>
</section>`;
}

/** The full board page of open incidents with their bounded notes and history. */
function renderBoard(incidents: readonly BoardIncident[], notesOmitted: boolean): string {
  const notice = notesOmitted
    ? `<p class="notice" role="status">Only the first ${PAGE_NOTE_LIMIT} notes in incident and note order are shown; further notes are omitted and not shown.</p>\n`
    : "";
  const body =
    incidents.length === 0
      ? `<p class="empty">There are no open incidents right now.</p>`
      : incidents.map((incident) => renderIncident(incident, notesOmitted)).join("\n");
  return pageHtml(
    "Incident board",
    `<p class="lede">Open incidents and their notes.</p>\n${notice}${body}`,
  );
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

    if (request.method === "GET" && (path === "/" || path === "/incidents")) {
      if (path === "/" && wantsHtml(request)) {
        const board = await boardOf(own, openIncidents, openIds);
        return html(renderBoard(board.incidents, board.notesOmitted));
      }
      const notesByIncident = new Map<number, NoteRow[]>();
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

    if (request.method === "POST" && path === "/board/notes") {
      const form = formFieldsOf(await request.text(), FORM_NOTE_FIELDS);
      if (form.duplicate !== null) {
        return boardError(
          400,
          `The form field "${form.duplicate}" was given more than once (a duplicate field), so the note was not saved.`,
        );
      }
      const input = noteInputOf(form.fields, "form");
      if (input === null) {
        return boardError(400, "Enter an incident and a non-blank note body, then try again.");
      }
      const result = await createNote(own, openIds, input);
      if (result.kind === "incident-not-open") {
        return boardError(404, "That incident is not open or does not exist.");
      }
      if (result.kind === "not-created") {
        return boardError(500, "The note could not be saved right now. Try again.");
      }
      return redirectToBoard();
    }

    if (request.method === "POST" && path.startsWith("/board/notes/")) {
      const rest = path.slice("/board/notes/".length);
      if (rest.length === 0 || rest.includes("/")) {
        return boardError(404, "That note is not available.");
      }
      const form = formFieldsOf(await request.text(), FORM_NOTE_FIELDS);
      if (form.duplicate !== null) {
        return boardError(
          400,
          `The form field "${form.duplicate}" was given more than once (a duplicate field), so the note was not saved.`,
        );
      }
      const body = bodyOf(form.fields);
      if (body === null) {
        return boardError(400, "Enter a non-blank note body, then try again.");
      }
      const noteId = noteIdOf(rest);
      if (noteId === null) {
        return boardError(404, "That note is not available.");
      }
      const result = await updateNote(own, openIds, noteId, body);
      if (result.kind === "unavailable") {
        return boardError(404, "That note is not available.");
      }
      return redirectToBoard();
    }

    if (request.method === "POST" && path === "/notes") {
      const parsed = parseJson(await request.text());
      const input = noteInputOf(parsed, "json");
      if (input === null) return badRequest();
      const result = await createNote(own, openIds, input);
      if (result.kind === "incident-not-open") return notFound();
      if (result.kind === "not-created") return json({ error: "note not created" }, 500);
      return json(result.note, 201);
    }

    if (request.method === "POST" && path.startsWith("/notes/")) {
      const rest = path.slice("/notes/".length);
      if (rest.length === 0 || rest.includes("/")) return notFound();
      const noteId = noteIdOf(rest);
      const parsed = parseJson(await request.text());
      const body = bodyOf(parsed);
      if (body === null) return badRequest();
      if (noteId === null) return notFound();
      const result = await updateNote(own, openIds, noteId, body);
      if (result.kind === "unavailable") return notFound();
      return json(result.note, 200);
    }

    const historyMatch = /^\/notes\/([^/]+)\/history$/.exec(path);
    if (request.method === "GET" && historyMatch !== null) {
      const segment = historyMatch[1];
      const noteId = segment === undefined ? null : noteIdOf(segment);
      if (noteId === null) return notFound();
      if ((await visibleNoteOf(own, openIds, noteId)) === undefined) return notFound();
      const changes = await own.history(notes, { id: noteId });
      return json(changes);
    }

    return notFound();
  },
});
