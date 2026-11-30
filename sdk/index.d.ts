// @vm/sdk: what an Application is written with (blackbox/CONTRACT.md, "The SDK").
//
//   manifest.ts:   export default defineManifest({ name, description, resources })
//   src/index.ts:  export default defineApp(manifest, { fetch(request, ctx) { ... } })
//
//   ctx.user().db("devops")   a shared database declared in manifest.ts, as the User
//   ctx.user().ownDb()        the Application's own database, as the User
//   ctx.app().ownDb()         the Application's own database, as the Application
//   ctx.user().storage("marketing")  a Storage Resource declared in manifest.ts, as the User
//
// A handle is a Drizzle database typed with that database's structure: a
// shared one from resources/<name>/ (linked by its generated index.ts), the
// own one from src/db/schema.ts (tsconfig "paths": "@vm/own-structure").
// The types guide; the platform decides. Every operation is decided by the
// host from the request in flight, and the database role is the boundary.

import type { PgTable, PgTransactionConfig } from "drizzle-orm/pg-core";
import type { PgRemoteDatabase } from "drizzle-orm/pg-proxy";
import type * as OwnStructureModule from "@vm/own-structure";

declare const contextBrand: unique symbol;

// ---------------------------------------------------------------- manifest

/** An Access level a Manifest declares. (`structure` is for building only.) */
export type DeclaredAccess = "read" | "write";

/** A shared database the Application uses. */
export interface DatabaseDeclaration {
  readonly kind: "postgres";
  readonly access: DeclaredAccess;
}

/** A Storage Resource (a named place of files) the Application uses. */
export interface StorageDeclaration {
  readonly kind: "storage";
  readonly access: "read" | "write";
}

/** A Resource the Application uses: a shared database or a Storage Resource. */
export type ResourceDeclaration = DatabaseDeclaration | StorageDeclaration;

export interface Manifest {
  /** The Application's name: a lower-case DNS label, as the platform's API takes it. */
  readonly name: string;
  /** One sentence saying what the Application does, and for whom. */
  readonly description: string;
  /** Every Resource the Application uses (shared databases and Storage), by its name. */
  readonly resources: { readonly [name: string]: ResourceDeclaration };
}

/** Write the argument as a plain literal: the platform reads manifest.ts without running it. */
export declare function defineManifest<const M extends Manifest>(manifest: M): M;

// ---------------------------------------------------------------- refusals and failures

/** How much of a Resource a Grant opens; each level includes the one before. */
export type AccessLevel = "structure" | "read" | "write";

/**
 * What a refused `fetch` says besides its reason (blackbox/CONTRACT.md,
 * "Outbound calls: Who may call what"). Every refusal of a `fetch` has
 * `host`; one at a redirect also has `redirected_from`.
 */
interface OutboundDetail {
  /**
   * The host the call is to, with its port when that is not 443, as an entry
   * of the list is written; null when the address has no host.
   */
  readonly host: string | null;
  /** The host that sent the redirect, when the refused call was one a redirect led to. */
  readonly redirected_from?: string;
}

/** Which condition refused the operation, and what else the host said about it. */
export type Refusal =
  | ({ readonly reason: "no-request" } & Partial<OutboundDetail>)
  | { readonly reason: "unknown-operation" }
  | { readonly reason: "not-own-database"; readonly resource: string }
  | {
      readonly reason: "not-declared";
      readonly resource: string;
      /** The kind the operation works on, when the kinds matter (always for Storage). */
      readonly kind?: string;
      /** The other kind the name is declared as. */
      readonly declared_kind?: string;
    }
  | {
      readonly reason: "not-registered";
      readonly resource: string;
      /** The kind the operation works on, when the kinds matter (always for Storage). */
      readonly kind?: string;
      /** The other kind a Resource of that name is registered as. */
      readonly registered_kind?: string;
    }
  | {
      readonly reason: "declared-lower";
      readonly resource: string;
      readonly declared: AccessLevel;
      readonly needed: AccessLevel;
    }
  | {
      readonly reason: "no-grant";
      readonly resource: string;
      readonly user: string;
      readonly needed: AccessLevel;
      readonly held: AccessLevel | null;
      readonly contact: string;
    }
  | { readonly reason: "grants-unknown"; readonly resource: string }
  | ({ readonly reason: "log-unavailable"; readonly resource?: string } & Partial<OutboundDetail>)
  | ({ readonly reason: "application-disabled" } & Partial<OutboundDetail>)
  // The four of a `fetch` to the outside, in the order the host decides them.
  /** The address is not `https:`, has a user or password, or is not an address. */
  | ({ readonly reason: "not-https" } & OutboundDetail)
  /** The host is the installation's own domain or a name beneath it. */
  | ({ readonly reason: "platform-itself" } & OutboundDetail)
  /** No entry of the Platform administrators' list allows the host and port. */
  | ({ readonly reason: "host-not-listed" } & OutboundDetail)
  /** The host is, or resolves to, an address that is not of the public Internet. */
  | ({ readonly reason: "address-not-allowed" } & OutboundDetail);

/**
 * An operation the platform refused. Escaping `fetch`, it becomes the
 * response 403 with `{ refusal, fix }`. Only the platform makes one.
 */
export declare class Refused extends Error {
  private constructor();
  readonly name: "Refused";
  /** Which condition failed, as the host gave it. */
  readonly refusal: Refusal;
  /** One sentence saying what to do. */
  readonly fix: string;
}

/**
 * Which kind of failure the host reported (blackbox/CONTRACT.md: "Operations
 * on a shared database", "Transactions", "Storage" and "Outbound calls").
 * `database` has a SQLSTATE `code`; `limit` names the `limit` that ended it.
 */
export type OperationErrorKind =
  | "body-failed"
  | "body-not-replayable"
  | "database"
  | "full"
  | "invalid-key"
  | "key-conflict"
  | "limit"
  | "malformed"
  | "no-transaction"
  | "not-reachable"
  | "read-only-resource"
  | "redirect"
  | "statement"
  | "transaction-aborted"
  | "unavailable"
  | "unreachable";

/** What a `limit` failure's `limit` names: the bound that ended the operation. */
export type LimitWord =
  | "arguments"
  | "bytes"
  | "calls"
  | "headers"
  | "redirects"
  | "rows"
  | "time"
  | "transactions";

/** The host's error for an operation that failed without being refused. */
export interface OperationError {
  /** What kind of failure; the other fields depend on it. */
  readonly kind: OperationErrorKind;
  /** The bound that ended the operation, when `kind` is `limit`. */
  readonly limit?: LimitWord;
  readonly [detail: string]: unknown;
}

/**
 * An operation that failed without being refused: Postgres refused or
 * failed the statement, the statement check refused it, a limit ended it,
 * or the database could not be reached. Escaping `fetch`, it is the
 * platform's fixed 500. Only the platform makes one.
 */
export declare class OperationFailed extends Error {
  private constructor();
  readonly name: "OperationFailed";
  /** The host's `error.kind` (`unknown` when the host's answer had none the SDK could read). */
  readonly kind: OperationErrorKind | "unknown";
  /** The SQLSTATE, when `kind` is `database`. */
  readonly code: string | undefined;
  /** The host's whole error object. */
  readonly detail: OperationError;
}

// ---------------------------------------------------------------- databases

/** Filled in by each pulled Resource's generated resources/<name>/index.ts. */
export interface SharedStructures {}

/** The own database's structure: src/db/schema.ts. */
export type OwnStructure = typeof OwnStructureModule;

type Structure = Record<string, unknown>;

/** What no handle offers: raw SQL. `transaction` is the SDK's own, below. */
type NotOffered = "execute" | "transaction";

/** Drizzle's `tx` on a database of structure `S`. */
type DrizzleTransaction<S extends Structure> = Parameters<Parameters<PgRemoteDatabase<S>["transaction"]>[0]>[0];

/**
 * The second argument of `transaction`, Drizzle's: `isolationLevel`
 * (`read committed`, `repeatable read`, `serializable`) and `accessMode`
 * (`read write`, `read only`).
 */
export type TransactionConfig = Pick<PgTransactionConfig, "isolationLevel" | "accessMode">;

/**
 * The `tx` a transaction's callback is given: the same database, inside the
 * transaction. Transactions cannot be nested, so it has no `transaction`;
 * `tx.rollback()` rolls back and makes `transaction` reject with Drizzle's
 * `TransactionRollbackError`. Its isolation level and access mode are the
 * second argument of `transaction`: Drizzle's `setTransaction` sends a `SET`
 * statement, which the platform refuses, so it is not offered either.
 */
export type Transaction<S extends Structure> = Omit<DrizzleTransaction<S>, NotOffered | "setTransaction">;

/**
 * A Drizzle database on a database the Application may change.
 * `transaction(callback, config?)` commits when the callback returns (and
 * resolves to what it returned), and rolls everything back when it throws
 * (and rejects with that same error).
 */
export type Database<S extends Structure> = Omit<PgRemoteDatabase<S>, NotOffered> & {
  transaction<T>(callback: (tx: Transaction<S>) => Promise<T>, config?: TransactionConfig): Promise<T>;
};

type Reading = "select" | "selectDistinct" | "selectDistinctOn" | "$count" | "query" | "$with";

type DeclaredAtRead<N extends string> =
  `'${N}' is declared at 'read' in manifest.ts. Declare it at 'write' to change rows.`;

/** What a database declared at `read` offers besides its reads: no change of rows. */
type OnlyReads<N extends string, S extends Structure> = {
  with(
    ...queries: Parameters<PgRemoteDatabase<S>["with"]>
  ): Pick<ReturnType<PgRemoteDatabase<S>["with"]>, "select" | "selectDistinct" | "selectDistinctOn">;
  insert(this: DeclaredAtRead<N>, ...args: unknown[]): never;
  update(this: DeclaredAtRead<N>, ...args: unknown[]): never;
  delete(this: DeclaredAtRead<N>, ...args: unknown[]): never;
};

/** The `tx` of a transaction through a handle declared at `read`: reads only, always read-only. */
export type ReadOnlyTransaction<N extends string, S extends Structure> = Pick<
  DrizzleTransaction<S>,
  Reading | "rollback"
> &
  OnlyReads<N, S>;

/**
 * A Drizzle database that only reads: the Resource is declared at `read`.
 * Its transactions are read-only whatever `accessMode` says.
 */
export type ReadOnlyDatabase<N extends string, S extends Structure> = Pick<PgRemoteDatabase<S>, Reading> &
  OnlyReads<N, S> & {
    transaction<T>(
      callback: (tx: ReadOnlyTransaction<N, S>) => Promise<T>,
      config?: TransactionConfig,
    ): Promise<T>;
  };

/** What `db(name)` is when the Resource has no generated link. */
type NotPulled<N extends string> =
  `The structure of '${N}' has not been pulled. Add resources/${N}/schema.ts and its generated index.ts.`;

type Declarations = Manifest["resources"];

type SharedDatabase<R extends Declarations, N extends keyof R & string> = N extends keyof SharedStructures
  ? SharedStructures[N] extends infer S extends Structure
    ? R[N]["access"] extends "write"
      ? Database<S>
      : ReadOnlyDatabase<N, S>
    : never
  : NotPulled<N>;

// ---------------------------------------------------------------- Change history

/**
 * What a change of structure that changed data was (blackbox/CONTRACT.md,
 * "Changes of structure that change data"): one member per `change`. Names
 * of columns are the database's; types as Postgres's `format_type` prints
 * them, a type that is not Postgres's own with its schema.
 */
export type StructureChange =
  /** A column's type was changed (with or without `USING`). */
  | { change: "column-type"; column: string; from: string; to: string }
  /** A column was dropped. */
  | { change: "column-dropped"; column: string }
  /** The table was dropped, and none is there under its name. */
  | { change: "table-dropped" }
  /** Another table is there under the name. */
  | { change: "table-replaced" }
  /** Postgres wrote the table's rows anew, and no `column-type` entry shows why. */
  | { change: "table-rewritten" }
  /** A value of the enum `type` was renamed; `columns` of this table have that type. */
  | { change: "enum-value-renamed"; type: string; from: string; to: string; columns: string[] }
  /** A partition (`schema.table`) was attached to the table. */
  | { change: "partition-attached"; partition: string }
  /** A partition (`schema.table`) was detached from the table. */
  | { change: "partition-detached"; partition: string };

/** What every change has, of a row or of the structure. */
interface ChangeCommon {
  /**
   * The change's place in the history, as decimal digits; later changes
   * have greater ids. Pass it as `before` to page back.
   */
  readonly id: string;
  /** When the change was made. */
  readonly at: Date;
  /** The User in flight when the change was made; for a migration, the Contributor who sent the Version. */
  readonly userId: string;
  readonly application: string;
  readonly actor: "user" | "application" | "migration";
  /** The request's id, as in the Operation log; null for a migration. */
  readonly request: string | null;
  /** The migration's name, for a migration; null otherwise. */
  readonly migration: string | null;
}

/**
 * One change of a row, as the Change history recorded it. `old` and `new`
 * are rows of the table as `select()` gives them, read in the table's
 * present shape: a column dropped since is not there, a column added or
 * renamed since is null in rows from before that.
 */
export interface RowChange<T extends PgTable> extends ChangeCommon {
  readonly kind: "insert" | "update" | "delete";
  /** The whole row before; null for an insert. */
  readonly old: T["$inferSelect"] | null;
  /** The whole row after; null for a delete. */
  readonly new: T["$inferSelect"] | null;
  /**
   * For an update, the properties whose value differs, in the order the
   * Drizzle table declares them; then any column it does not declare (one
   * the table no longer has, say) by its database name. Null for an insert
   * and a delete.
   */
  readonly changed: string[] | null;
  readonly structure: null;
}

/** A change of the table's structure that changed data, made by a migration. */
export interface StructureEntry extends ChangeCommon {
  readonly kind: "structure";
  readonly old: null;
  readonly new: null;
  readonly changed: null;
  /** What changed. */
  readonly structure: StructureChange;
}

/** One change of the table's history, narrowed by `kind`. */
export type Change<T extends PgTable> = RowChange<T> | StructureEntry;

type ColumnsOf<T extends PgTable> = T["_"]["columns"];

/** The properties of the columns declared with `.primaryKey()`, with their values' types. */
type DeclaredKey<T extends PgTable> = {
  [K in keyof ColumnsOf<T> as ColumnsOf<T>[K]["_"]["isPrimaryKey"] extends true
    ? K
    : never]: ColumnsOf<T>[K]["_"]["data"];
};

/**
 * The key of one row: its primary key's properties. Checked here for a
 * primary key declared on its column with `.primaryKey()`; for one declared
 * on the table, at run time.
 */
export type HistoryKey<T extends PgTable> = keyof DeclaredKey<T> extends never
  ? { readonly [property: string]: unknown }
  : { readonly [K in keyof DeclaredKey<T>]: DeclaredKey<T>[K] };

export interface HistoryOptions {
  /** How many changes at most: an integer from 1 to 1000; 100 when left out. */
  readonly limit?: number;
  /** A change's `id`: only changes older than it are answered. */
  readonly before?: string;
}

/** What the own database's handles have besides Drizzle's. */
interface ReadsHistory {
  /**
   * The Change history of `table`, newest first: of the row whose primary
   * key is `key`, or, without `key`, of every row. The history is kept
   * under the key a row had before each change; a change of the table's
   * structure is in every row's history. One host operation `history`, as
   * this handle's actor.
   */
  history<T extends PgTable>(table: T, key?: HistoryKey<T>, options?: HistoryOptions): Promise<Change<T>[]>;
}

/** A handle of the own database: a Drizzle database, and its Change history. */
export type OwnDatabase = Database<OwnStructure> & ReadsHistory;

// ---------------------------------------------------------------- Storage

/** A file's metadata, as every Storage answer gives it. */
export interface FileInfo {
  readonly key: string;
  /** Bytes. */
  readonly size: number;
  readonly contentType: string;
  /** The time of the file's last change, to the second. */
  readonly lastModified: Date;
}

/**
 * A file the host opened, as `get` answers it. `body` is the stream the
 * host feeds as the code reads it, in chunks of at most 64 KiB: the file
 * never enters the Application's memory whole unless the code reads it
 * so. It is the file as it was when it was opened, and ends after
 * exactly `size` bytes.
 */
export interface StoredFile extends FileInfo {
  /** The file's bytes, fed by the host as it is read: a Response's body as it is. */
  readonly body: ReadableStream<Uint8Array>;
  /** True once the body began to be read. */
  readonly bodyUsed: boolean;
  /**
   * Each of these four reads the stream to its end, so each can be used
   * once, and none after `body` was read: a second use rejects with a
   * TypeError, as a Response's does. `text()` reads the body as UTF-8
   * (malformed bytes become U+FFFD).
   */
  arrayBuffer(): Promise<ArrayBuffer>;
  bytes(): Promise<Uint8Array>;
  text(): Promise<string>;
  json(): Promise<unknown>;
}

export interface ListOptions {
  /** Only keys that begin with it; "" without it. */
  readonly prefix?: string;
  /** Roll up every key holding a `/` after the prefix into its folder. */
  readonly delimiter?: "/";
  /**
   * The most files and folders a page holds: 1 to 1000; 100 without it. A
   * page may hold fewer, even none, and still have a cursor.
   */
  readonly limit?: number;
  /** A cursor a list of the same prefix and delimiter answered: the next page. */
  readonly cursor?: string;
}

export interface FileList {
  readonly files: readonly FileInfo[];
  /** With delimiter "/" only; each ends with "/". */
  readonly folders: readonly string[];
  /**
   * null only when nothing follows. A page may be short (fewer than `limit`,
   * even empty) and still have a cursor: go on with it until it is null.
   */
  readonly cursor: string | null;
}

/**
 * What a put writes: a stream (fed to the host as it is read), a string
 * (written as UTF-8), an ArrayBuffer, an ArrayBufferView, a Blob, or null
 * (an empty file — a request with no body has `request.body` null).
 */
export type FileBody =
  | ReadableStream<Uint8Array>
  | string
  | ArrayBuffer
  | ArrayBufferView
  | Blob
  | null;

export interface PutOptions {
  /** 1 to 255 printable ASCII characters holding a `/`; without it, the key's extension gives it. */
  readonly contentType?: string;
}

type FilesDeclaredAtRead<N extends string> =
  `'${N}' is declared at 'read' in manifest.ts. Declare it at 'write' to change files.`;

/**
 * A Storage Resource declared at `read`, as the User: reads only. Each call
 * is one host operation. `N` is its name, for the message of a change made
 * through it.
 */
export interface ReadOnlyStorage<N extends string = string> {
  /** The file's metadata, or null when no file has the key. */
  head(key: string): Promise<FileInfo | null>;
  /** The file read whole, or null when no file has the key. */
  get(key: string): Promise<StoredFile | null>;
  /** A page of the keys beginning with the prefix, in the byte order of their UTF-8. */
  list(options?: ListOptions): Promise<FileList>;
  put(this: FilesDeclaredAtRead<N>, key: string, body: FileBody, options?: PutOptions): Promise<FileInfo>;
  delete(this: FilesDeclaredAtRead<N>, key: string): Promise<void>;
}

/**
 * A Storage Resource declared at `write`, as the User. Each call is one host
 * operation. `Name` is its name.
 */
export interface Storage<Name extends string = string> extends ReadOnlyStorage<Name> {
  /** Creates the file or replaces it whole; resolves to its metadata as written. */
  put(key: string, body: FileBody, options?: PutOptions): Promise<FileInfo>;
  /** Removes the file if there is one, and every folder it leaves empty. */
  delete(key: string): Promise<void>;
}

type StorageHandle<R extends Declarations, N extends keyof R & string> = R[N]["access"] extends "write"
  ? Storage<N>
  : ReadOnlyStorage<N>;

// ---------------------------------------------------------------- context

/** Acting as the User of the request: the Resources declared in manifest.ts, and the own database. */
export interface ActingAsUser<R extends Declarations> {
  readonly id: string;
  readonly groups: readonly string[];
  /** A shared database declared in manifest.ts (kind "postgres"), with this User's Access. */
  // The names are written out here, not through an alias, so that a
  // compile error lists them.
  db<N extends keyof { [K in keyof R & string as R[K] extends { readonly kind: "postgres" } ? K : never]: 0 }>(
    name: N,
  ): SharedDatabase<R, N & keyof R & string>;
  /** A Storage Resource declared in manifest.ts (kind "storage"), with this User's Access. */
  storage<N extends keyof { [K in keyof R & string as R[K] extends { readonly kind: "storage" } ? K : never]: 0 }>(
    name: N,
  ): StorageHandle<R, N & keyof R & string>;
  /** The Application's own database, as this User. */
  ownDb(): OwnDatabase;
}

/** Acting as the Application itself: its own database only. */
export interface ActingAsApplication {
  /** The Application's own database, as the Application. */
  ownDb(): OwnDatabase;
}

/** Made by the platform for each request; Application code cannot make one. */
export interface TrustedContext<M extends Manifest> {
  readonly [contextBrand]: "TrustedContext";
  /** The User of the request in flight. */
  user(): ActingAsUser<M["resources"]>;
  /** The Application acting as itself. */
  app(): ActingAsApplication;
}

export interface Handlers<M extends Manifest> {
  fetch(request: Request, ctx: TrustedContext<M>): Response | Promise<Response>;
}

/** The Application, as src/index.ts exports it by default. */
export interface App<M extends Manifest> {
  readonly manifest: M;
  fetch(request: Request, ctx: TrustedContext<M>): Response | Promise<Response>;
}

export declare function defineApp<const M extends Manifest>(manifest: M, handlers: Handlers<M>): App<M>;
