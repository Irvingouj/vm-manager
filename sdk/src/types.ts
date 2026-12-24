// @vm/sdk's public types: what an Application is written with (blackbox/CONTRACT.md, "The SDK").
//
//   manifest.ts:   export default defineManifest({ name, description, resources, static? })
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
import type {
  AccessLevel,
  ChangeActor,
  FailureKind,
  KeyRule,
  LimitWord,
  RefusalReason,
  ResourceKind,
  StatementReason,
  StructureWord,
} from "./vocabulary.js";

// The host's words are generated (vocabulary.ts, from the host's own enums).
export type { AccessLevel, ChangeActor, FailureKind, LimitWord, RefusalReason, ResourceKind, StatementReason, StructureWord };

export declare const contextBrand: unique symbol;

// ---------------------------------------------------------------- manifest

/** An Access level a Manifest declares. (`structure` is for building only.) */
export type DeclaredAccess = Exclude<AccessLevel, "structure">;

/** A shared database the Application uses. */
export interface DatabaseDeclaration {
  readonly kind: Extract<ResourceKind, "postgres">;
  readonly access: DeclaredAccess;
}

/** A Storage Resource (a named place of files) the Application uses. */
export interface StorageDeclaration {
  readonly kind: Extract<ResourceKind, "storage">;
  readonly access: DeclaredAccess;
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
  /** Names only. An administrator binds each Secret to one HTTPS host. */
  readonly secrets?: readonly string[];
  readonly jobs?: readonly string[];
  /**
   * The folder of the project whose files the Application serves at their
   * paths, with no code run (blackbox/CONTRACT.md, "Static files").
   */
  readonly static?: StaticFiles;
}

/** The `static` member of the Manifest. */
export interface StaticFiles {
  /** A folder inside the project, relative to its root (`public`). */
  readonly directory: string;
  /**
   * What a path with no file does: reaches the handler (`"handler"`, when
   * left out), or, for a page's navigation, is answered by `index.html`.
   */
  readonly notFound?: "handler" | "single-page-application";
}

// ---------------------------------------------------------------- refusals and failures

/**
 * What a refused `fetch` says besides its reason (blackbox/CONTRACT.md,
 * "Outbound calls: Who may call what"). Every refusal of a `fetch` has
 * `host`; one at a redirect also has `redirected_from`.
 */
export interface OutboundDetail {
  /**
   * The host the call is to, with its port when that is not 443, as an entry
   * of the list is written; null when the address has no host.
   */
  readonly host: string | null;
  /** The host that sent the redirect, when the refused call was one a redirect led to. */
  readonly redirected_from?: string;
}

/** What the host said of a refusal: its `reason`, and what else it says of that reason. */
export type RefusalDetail =
  | ({ readonly reason: "no-request" } & Partial<OutboundDetail>)
  | { readonly reason: "unknown-operation" }
  | { readonly reason: "not-own-database"; readonly resource: string }
  | {
      readonly reason: "not-declared";
      readonly resource: string;
      /** The kind the operation works on, when the kinds matter (always for Storage). */
      readonly kind?: ResourceKind;
      /** The other kind the name is declared as. */
      readonly declared_kind?: ResourceKind;
    }
  | {
      readonly reason: "not-registered";
      readonly resource: string;
      /** The kind the operation works on, when the kinds matter (always for Storage). */
      readonly kind?: ResourceKind;
      /** The other kind a Resource of that name is registered as. */
      readonly registered_kind?: ResourceKind;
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
      /** The Grant that gives `held`: the person's own, a Group's or everyone's; null when `held` is. */
      readonly through: GrantHolder | null;
      readonly contact: string;
    }
  | { readonly reason: "grants-unknown"; readonly resource: string }
  | ({ readonly reason: "log-unavailable"; readonly resource?: string } & Partial<OutboundDetail>)
  | ({ readonly reason: "application-disabled" } & Partial<OutboundDetail>)
  // Refusals of a `fetch` to the outside.
  /** The address is not `https:`, has a user or password, or is not an address. */
  | ({ readonly reason: "not-https" } & OutboundDetail)
  /** The host is the installation's own domain or a name beneath it. */
  | ({ readonly reason: "platform-itself" } & OutboundDetail)
  /** No entry of the Platform administrators' list allows the host and port. */
  | ({ readonly reason: "host-not-listed" } & OutboundDetail)
  /** The host is, or resolves to, an address that is not of the public Internet. */
  | ({ readonly reason: "address-not-allowed" } & OutboundDetail)
  /** The request cannot use the named Secret at this destination. */
  | ({ readonly reason: "secret-unavailable" } & OutboundDetail);

/** Who holds the Grant that decides a `no-grant`: the person, a Group, or everyone. */
export type GrantHolder =
  | { readonly user: string }
  | {
      readonly group: string;
      /** A Group from the company's directory, or one of the platform's own. */
      readonly source: "directory" | "platform";
    }
  | { readonly everyone: true };

/** What every failure of an operation has besides its `kind`; the host may say more. */
export interface FailureCommon {
  readonly message?: string;
  readonly [field: string]: unknown;
}

/**
 * What the host said of a failure (blackbox/CONTRACT.md: "Operations on a
 * shared database", "Transactions", "Storage" and "Outbound calls"): its
 * `kind`, and what else it says of that kind.
 */
export type FailureDetail = {
  readonly [K in FailureKind]: FailureCommon & { readonly kind: K } & FailureExtra<K>;
}[FailureKind];

/** What a kind of failure says that every failure does not. */
interface FailureFields {
  /** Postgres refused or failed the statement: the SQLSTATE. */
  readonly database: { readonly code: string };
  /** A bound ended the operation. */
  readonly limit: { readonly limit: LimitWord };
  /** The statement check refused the statement. */
  readonly statement: { readonly reason: StatementReason };
  /** A Storage key broke a rule. */
  readonly "invalid-key": { readonly rule: KeyRule };
  /** A `get`'s range starts past the end of the file: the file's whole size in bytes. */
  readonly "range-not-satisfiable": { readonly size: number };
}

type FailureExtra<K extends FailureKind> = K extends keyof FailureFields ? FailureFields[K] : unknown;

/** What the SDK says when the platform's answer is not what the contract promises. */
export interface UnreadableDetail {
  /** Which answer, and what was wrong with it. */
  readonly what: string;
}

/**
 * What the SDK says when the platform used a word it does not know (a
 * newer platform than this SDK): the word, and the host's whole object.
 */
export interface UnknownDetail {
  readonly word: string | null;
  readonly raw: { readonly [field: string]: unknown };
}

/** The `detail` of a `PlatformError`, for each `code`. */
export type ErrorDetails = {
  readonly [R in RefusalReason]: Extract<RefusalDetail, { readonly reason: R }>;
} & {
  readonly [K in FailureKind]: Extract<FailureDetail, { readonly kind: K }>;
} & {
  readonly unreadable: UnreadableDetail;
  readonly unknown: UnknownDetail;
};

/** What an operation's error is called: the host's refusal reasons and failure kinds, and the SDK's own. */
export type ErrorCode = keyof ErrorDetails;

// ---------------------------------------------------------------- databases

/** Filled in by each pulled Resource's generated resources/<name>/index.ts. */
export interface SharedStructures {}

/** The own database's structure: src/db/schema.ts. */
export type OwnStructure = typeof OwnStructureModule;

export type Structure = Record<string, unknown>;

/** What no handle offers: raw SQL. `transaction` is the SDK's own, below. */
export type NotOffered = "execute" | "transaction";

/** Drizzle's `tx` on a database of structure `S`. */
export type DrizzleTransaction<S extends Structure> = Parameters<Parameters<PgRemoteDatabase<S>["transaction"]>[0]>[0];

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

export type Reading = "select" | "selectDistinct" | "selectDistinctOn" | "$count" | "query" | "$with";

export type DeclaredAtRead<N extends string> =
  `'${N}' is declared at 'read' in manifest.ts. Declare it at 'write' to change rows.`;

/** What a database declared at `read` offers besides its reads: no change of rows. */
export type OnlyReads<N extends string, S extends Structure> = {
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
export type NotPulled<N extends string> =
  `The structure of '${N}' has not been pulled. Add resources/${N}/schema.ts and its generated index.ts.`;

export type Declarations = Manifest["resources"];

export type SharedDatabase<R extends Declarations, N extends keyof R & string> = N extends keyof SharedStructures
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

// Every word of the host's list has a member, and every member a word.
type Same<A, B> = [A] extends [B] ? ([B] extends [A] ? true : false) : false;
type Assert<T extends true> = T;
type StructureWordsAreAllMembers = Assert<Same<StructureWord, StructureChange["change"]>>;
// The same for the refusals: a reason of the host has a `RefusalDetail`, and each detail's reason is the host's.
type RefusalReasonsAreAllDetails = Assert<Same<RefusalReason, RefusalDetail["reason"]>>;
type FailureKindsAreAllDetails = Assert<Same<FailureKind, FailureDetail["kind"]>>;

/** What every change has, of a row or of the structure. */
export interface ChangeCommon {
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
  readonly actor: ChangeActor;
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

export type ColumnsOf<T extends PgTable> = T["_"]["columns"];

/** The properties of the columns declared with `.primaryKey()`, with their values' types. */
export type DeclaredKey<T extends PgTable> = {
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

type OwnTable = Extract<OwnStructure[keyof OwnStructure], PgTable>;

/** What the own database's handles have besides Drizzle's. */
export interface ReadsHistory {
  /**
   * The Change history of `table`, newest first: of the row whose primary
   * key is `key`, or, without `key`, of every row. The history is kept
   * under the key a row had before each change; a change of the table's
   * structure is in every row's history. One host operation `history`, as
   * this handle's actor.
   */
  history<T extends PgTable>(
    table: T & Extract<T, OwnTable>,
    key?: HistoryKey<T>,
    options?: HistoryOptions,
  ): Promise<Change<T>[]>;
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
  /**
   * A strong validator: at most 64 characters of [0-9a-f], opaque. The same
   * for every read of an unchanged file, new after every `put` of the key;
   * not a hash of the bytes.
   */
  readonly etag: string;
  /** `etag` in double quotes, ready for an `ETag` header. */
  readonly httpEtag: string;
}

/** The bytes a read holds: `length` of them from `offset`. */
export interface ByteRange {
  readonly offset: number;
  readonly length: number;
}

/**
 * A file the host opened, as `get` answers it. `body` is the stream the
 * host feeds as the code reads it, in chunks of at most 64 KiB: the file
 * never enters the Application's memory whole unless the code reads it
 * so. It is the file as it was when it was opened, and ends after
 * exactly `range.length` bytes.
 */
export interface StoredFile extends FileInfo {
  /** The bytes this read holds; a whole read: `{ offset: 0, length: size }`. */
  readonly range: ByteRange;
  /** The file's bytes (the range's), fed by the host as it is read: a Response's body as it is. */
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

/**
 * What a `get` answers when its `onlyIf` did not hold: the file's metadata,
 * which condition, and no body and no readers (`"body" in file` tells it
 * from a `StoredFile`).
 */
export interface UnservedFile extends FileInfo {
  readonly notServed: "not-modified" | "precondition-failed";
}

/**
 * The part of a file to read: `offset` (0 without it) and `length` (to the
 * end without it), at least one; or the last `suffix` bytes; or a request's
 * `Headers`, whose `Range` header the platform reads (RFC 9110 section 14).
 * Each number a whole non-negative safe integer.
 */
export type StorageRange =
  | { readonly offset: number; readonly length?: number }
  | { readonly offset?: number; readonly length: number }
  | { readonly suffix: number }
  | Headers;

/**
 * The condition to read on: the four members, or a request's `Headers`
 * (`If-Match`, `If-None-Match`, `If-Modified-Since`, `If-Unmodified-Since`
 * and, with a `Range` header read, `If-Range`; RFC 9110 section 13).
 */
export type StorageOnlyIf =
  | {
      readonly etagMatches?: string;
      readonly etagDoesNotMatch?: string;
      readonly uploadedBefore?: Date;
      readonly uploadedAfter?: Date;
    }
  | Headers;

/** `get`'s options, without a condition: its answer is a `StoredFile`. */
export interface ReadOptions {
  readonly range?: StorageRange;
  readonly onlyIf?: undefined;
}

/** `get`'s options with a condition: its answer may be an `UnservedFile`. */
export interface ConditionalReadOptions {
  readonly range?: StorageRange;
  readonly onlyIf: StorageOnlyIf;
}

/** What `serve` adds to every answer. */
export interface ServeInit {
  /** Added to every answer; none of the headers `serve` itself sets is replaced by one of these. */
  readonly headers?: HeadersInit;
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

export type FilesDeclaredAtRead<N extends string> =
  `'${N}' is declared at 'read' in manifest.ts. Declare it at 'write' to change files.`;

/**
 * A Storage Resource declared at `read`, as the User: reads only. Each call
 * is one host operation. `N` is its name, for the message of a change made
 * through it.
 */
export interface ReadOnlyStorage<N extends string = string> {
  /** The file's metadata, or null when no file has the key. */
  head(key: string): Promise<FileInfo | null>;
  /**
   * The file, or part of it by `options.range`, or null when no file has the
   * key. With `options.onlyIf` the answer may be an `UnservedFile` instead.
   * A range past the end rejects with a `PlatformError` of `range-not-satisfiable`.
   */
  get(key: string, options?: ReadOptions): Promise<StoredFile | null>;
  get(key: string, options: ConditionalReadOptions): Promise<StoredFile | UnservedFile | null>;
  /**
   * Answers a browser's `GET` or `HEAD` of the file: `200`, `206` with
   * `Content-Range`, `304`, `412`, `416`, `404` or `405`, with the headers a
   * player needs, in one host operation. The file is never in the
   * Application's memory.
   */
  serve(request: Request, key: string, init?: ServeInit): Promise<Response>;
  /** A page of the keys beginning with the prefix, in the byte order of their UTF-8. */
  list(options?: ListOptions): Promise<FileList>;
  put(this: FilesDeclaredAtRead<N>, key: string, body: FileBody, options?: PutOptions): Promise<FileInfo>;
  delete(this: FilesDeclaredAtRead<N>, key: string): Promise<void>;
}

/**
 * Writable private files or a Storage Resource declared at `write`. Each call is one host
 * operation. `Name` is its name.
 */
export interface Storage<Name extends string = string> extends ReadOnlyStorage<Name> {
  /** Creates the file or replaces it whole; resolves to its metadata as written. */
  put(key: string, body: FileBody, options?: PutOptions): Promise<FileInfo>;
  /** Removes the file if there is one, and every folder it leaves empty. */
  delete(key: string): Promise<void>;
}

export type StorageHandle<R extends Declarations, N extends keyof R & string> = R[N]["access"] extends "write"
  ? Storage<N>
  : ReadOnlyStorage<N>;

// ---------------------------------------------------------------- context

/** Who the User of a request is: what the platform hands the SDK, and what the Application reads. */
export interface UserIdentity {
  readonly id: string;
  readonly groups: readonly string[];
}

/** Acting as the User of the request: the Resources declared in manifest.ts, and the own database. */
export interface ActingAsUser<R extends Declarations, S extends string = never, J extends string = never> extends UserIdentity {
  /** Queue one occurrence for this User. Not available from inside a job. */
  enqueue(name: J, payload?: unknown): Promise<string>;
  /** Call the bound service as this User. Redirects are returned, never followed. */
  secret(name: S): { fetch(url: string, init?: RequestInit): Promise<Response> };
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
  /** Private to this User in this Application. No declaration or Grant needed. */
  ownStorage(): Storage;
}

/** Acting as the Application itself: its own database and private files. */
export interface ActingAsApplication {
  /** The Application's own database, as the Application. */
  ownDb(): OwnDatabase;
  /** Shared within this Application. Its code must enforce access. */
  ownStorage(): Storage;
}

/** Made by the platform for each request; Application code cannot make one. */
export interface TrustedContext<M extends Manifest, J extends JobName<M> = JobName<M>> {
  readonly [contextBrand]: "TrustedContext";
  /** The User of the request in flight. */
  user(): ActingAsUser<M["resources"], M extends { readonly secrets: readonly (infer S extends string)[] } ? S : never, J>;
  /** The Application acting as itself. */
  app(): ActingAsApplication;
}

type JobName<M> = M extends { readonly jobs: readonly (infer J extends string)[] } ? J : never;

export interface JobEvent<M extends Manifest> {
  /** Stable across attempts. Use for idempotent effects. */
  readonly id: string;
  readonly name: JobName<M>;
  readonly payload: unknown;
  readonly attempt: number;
  readonly scheduledAt: string;
}

export interface Handlers<M extends Manifest> {
  job?(event: JobEvent<M>, ctx: TrustedContext<M, never>): void | Promise<void>;
  fetch(request: Request, ctx: TrustedContext<M>): Response | Promise<Response>;
}

/** The Application, as src/index.ts exports it by default. */
export interface App<M extends Manifest> extends Handlers<M> {
  readonly manifest: M;
}
