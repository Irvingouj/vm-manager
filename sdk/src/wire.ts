// What the host answers, read once and checked (blackbox/CONTRACT.md, "The
// raw host interface", "Reading the Change history", "Storage"). Each wire
// shape has one parse here, and every other module of the SDK works with
// the typed result. An answer that is not the shape the contract promises
// is the platform's fault, not the Application's: the parse throws
// `unreadable()` (a plain `Error`, never a `Refused` or an `OperationFailed`,
// which are the host's own words) and nothing goes on with a guess. The
// words of a closed set (a change's `kind`, its `actor`, a structure's
// `change`) are read by a switch, so that a word the SDK does not know ends
// here too.

import type { StructureChange } from "./types.js";
import { hasOwn, isList, memberOf } from "./values.js";

/** The errors `unreadable()` made, so that they can be known again. */
const made = new WeakSet<Error>();

/**
 * What the SDK throws when the platform's answer is not what the contract
 * says: a plain `Error`, neither a `Refused` nor an `OperationFailed`,
 * which are what the host itself answers.
 */
export function unreadable(): Error {
  const error = new Error("the platform answered the operation with something the SDK cannot read");
  made.add(error);
  return error;
}

/** Whether `error` is one `unreadable()` made. */
export function isUnreadable(error: unknown): boolean {
  return error instanceof Error && made.has(error);
}

/** A string, or `unreadable()`. */
function text(value: unknown): string {
  if (typeof value !== "string") throw unreadable();
  return value;
}

/** A string or null, or `unreadable()`. */
function textOrNull(value: unknown): string | null {
  return value === null ? null : text(value);
}

/** A list of strings, or `unreadable()`. */
function texts(value: unknown): string[] {
  if (!isList(value)) throw unreadable();
  return value.map(text);
}

/** A number, or `unreadable()`. */
function num(value: unknown): number {
  if (typeof value !== "number") throw unreadable();
  return value;
}

/** One text value of a row (Postgres's own print of it), or null. */
export type Cell = string | null;

/** A row: one cell for each column. */
export type Cells = readonly Cell[];

/** A result: its columns, each column's type OID, and the rows as text. */
export interface Table {
  readonly columns: readonly string[];
  readonly types: readonly number[];
  readonly rows: readonly Cells[];
}

/** A row of `width` cells, or `unreadable()`. */
function cells(value: unknown, width: number): Cells {
  if (!isList(value) || value.length !== width) throw unreadable();
  return value.map((cell): Cell => (cell === null ? null : text(cell)));
}

/**
 * The columns and their types of an answer asked with `values: "text"`:
 * `columns` strings, `types` one number for each.
 */
function head(answer: unknown): { columns: string[]; types: number[] } {
  const columns = texts(memberOf(answer, "columns"));
  const given = memberOf(answer, "types");
  if (!isList(given) || given.length !== columns.length) throw unreadable();
  return { columns, types: given.map(num) };
}

/** The `ok` of `query` and `execute` asked with `values: "text"`. */
export function tableOf(answer: unknown): Table {
  const { columns, types } = head(answer);
  const given = memberOf(answer, "rows");
  if (!isList(given)) throw unreadable();
  return { columns, types, rows: given.map((row) => cells(row, columns.length)) };
}

/** The user or the application, or the migration, that made a change. */
export type Author = "user" | "application" | "migration";

function authorOf(value: unknown): Author {
  switch (value) {
    case "user":
    case "application":
    case "migration":
      return value;
    default:
      throw unreadable();
  }
}

/** What every change has. */
export interface WireCommon {
  readonly id: string;
  readonly at: string;
  readonly userId: string;
  readonly application: string;
  readonly actor: Author;
  readonly request: string | null;
  readonly migration: string | null;
}

/** One change of the history, discriminated by `kind`. */
export type WireChange = WireCommon &
  (
    | { readonly kind: "insert"; readonly new: Cells }
    | { readonly kind: "update"; readonly old: Cells; readonly new: Cells; readonly changed: readonly string[] }
    | { readonly kind: "delete"; readonly old: Cells }
    | { readonly kind: "structure"; readonly structure: StructureChange }
  );

/** The `structure` of a change of structure, one member for each `change` word. */
function structureOf(value: unknown): StructureChange {
  const field = (name: string): string => text(memberOf(value, name));
  if (!hasOwn(value, "change")) throw unreadable();
  switch (value.change) {
    case "column-type":
      return { change: "column-type", column: field("column"), from: field("from"), to: field("to") };
    case "column-dropped":
      return { change: "column-dropped", column: field("column") };
    case "table-dropped":
      return { change: "table-dropped" };
    case "table-replaced":
      return { change: "table-replaced" };
    case "table-rewritten":
      return { change: "table-rewritten" };
    case "enum-value-renamed":
      return {
        change: "enum-value-renamed",
        type: field("type"),
        from: field("from"),
        to: field("to"),
        columns: texts(memberOf(value, "columns")),
      };
    case "partition-attached":
      return { change: "partition-attached", partition: field("partition") };
    case "partition-detached":
      return { change: "partition-detached", partition: field("partition") };
    default:
      throw unreadable();
  }
}

/** One change of the history answer, of tables of `width` columns. */
function changeOf(value: unknown, width: number): WireChange {
  const field = (name: string): unknown => memberOf(value, name);
  const common: WireCommon = {
    id: text(field("id")),
    at: text(field("at")),
    userId: text(field("user_id")),
    application: text(field("application")),
    actor: authorOf(field("actor")),
    request: textOrNull(field("request")),
    migration: textOrNull(field("migration")),
  };
  const none = (name: string): void => {
    if (field(name) !== null) throw unreadable();
  };
  switch (field("kind")) {
    case "insert":
      none("old");
      none("changed");
      return { ...common, kind: "insert", new: cells(field("new"), width) };
    case "update":
      return {
        ...common,
        kind: "update",
        old: cells(field("old"), width),
        new: cells(field("new"), width),
        changed: texts(field("changed")),
      };
    case "delete":
      none("new");
      none("changed");
      return { ...common, kind: "delete", old: cells(field("old"), width) };
    case "structure":
      none("old");
      none("new");
      none("changed");
      return { ...common, kind: "structure", structure: structureOf(field("structure")) };
    default:
      throw unreadable();
  }
}

/** The `ok` of `history` asked with `values: "text"`. */
export interface WireHistory {
  readonly columns: readonly string[];
  readonly types: readonly number[];
  readonly changes: readonly WireChange[];
}

/** The `ok` of `history`. `types` is always there: the SDK asks for text. */
export function historyOf(answer: unknown): WireHistory {
  const { columns, types } = head(answer);
  const given = memberOf(answer, "changes");
  if (!isList(given)) throw unreadable();
  return { columns, types, changes: given.map((change) => changeOf(change, columns.length)) };
}

/** A file's metadata as the host answers it. */
export interface WireInfo {
  readonly key: string;
  readonly size: number;
  readonly contentType: string;
  readonly lastModified: string;
}

/** The metadata `storage.head`, `.put` and each file of `.list` answer. */
export function infoOf(value: unknown): WireInfo {
  return {
    key: text(memberOf(value, "key")),
    size: num(memberOf(value, "size")),
    contentType: text(memberOf(value, "content_type")),
    lastModified: text(memberOf(value, "last_modified")),
  };
}

/** A file the host opened: its metadata and the stream it feeds. */
export interface WireFile extends WireInfo {
  readonly body: ReadableStream<Uint8Array>;
}

/**
 * Whether `value` is a stream: what the platform's glue makes of a file's
 * body is the engine's own stream, which is read by what it has (`locked`,
 * `getReader`) and not by the class it came from.
 */
function isStream(value: unknown): value is ReadableStream<Uint8Array> {
  return typeof memberOf(value, "getReader") === "function" && typeof memberOf(value, "locked") === "boolean";
}

/** The file `storage.get` answers. */
export function fileOf(value: unknown): WireFile {
  const body = memberOf(value, "body");
  if (!isStream(body)) throw unreadable();
  return { ...infoOf(value), body };
}

/** A page of `storage.list`: files, folders, and where the next page starts. */
export interface WireList {
  readonly files: readonly WireInfo[];
  readonly folders: readonly string[];
  readonly cursor: string | null;
}

/** The `ok` of `storage.list`. */
export function listOf(value: unknown): WireList {
  const files = memberOf(value, "files");
  if (!isList(files)) throw unreadable();
  const cursor = memberOf(value, "cursor");
  return {
    files: files.map(infoOf),
    folders: texts(memberOf(value, "folders")),
    cursor: textOrNull(cursor),
  };
}
