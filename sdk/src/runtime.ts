// The SDK's runtime: turns the host's raw interface (blackbox/CONTRACT.md,
// "What an Application is handed" and "The raw host interface") into the
// Trusted context of "The SDK: What Application code is given". The bundle's
// entry (tooling/bundle.js) calls `serve` with the Application and its
// structures and registers the result as globalThis.default.
//
// A handle names only its target and actor. On every operation the host
// takes the User and Application from the request in flight.

import { createTableRelationsHelpers, extractTablesRelationalConfig } from "drizzle-orm";
import type { RelationalSchemaConfig, TablesRelationalConfig } from "drizzle-orm";
import type { PgDialect } from "drizzle-orm/pg-core";
import type { PgTransactionConfig, PreparedQueryConfig } from "drizzle-orm/pg-core";
import { PgProxyTransaction, PgRemoteDatabase, PgRemoteSession, type PreparedQuery } from "drizzle-orm/pg-proxy";
import { HostDialect, resultField } from "./columns.js";
import { PlatformError } from "./errors.js";
import { NOT_SHARED, type OwnTarget, readHistory } from "./history.js";
import { type Run, storageHandle } from "./storage.js";
import type { DeclaredAccess, Storage, UserIdentity } from "./types.js";
import { decodeRows, encodeParam, hasOwn, isApp, memberOf, rowsAsObjects } from "./values.js";
import { AccessLevelWords, type OperationActor, OperationActorWords } from "./vocabulary.js";
import { beginOf, rejectionOf, settle, tableOf } from "./wire.js";

const freeze = Object.freeze;

/** The Drizzle schema of a database: its tables and, for a shared one, its relations. */
type Schema = Record<string, unknown>;

/** Who an operation is made as. */
type Actor = OperationActor;

/** What a handle names: a Resource or the own database, and the actor. */
type Target = { readonly resource: string; readonly as: Actor } | OwnTarget;

/**
 * What the platform hands `fetch` of the handler (blackbox/CONTRACT.md,
 * "What an Application is handed"): the User of the request in flight.
 */
export interface RawContext {
  user(): UserIdentity;
  fetchWithSecret(name: string, url: string, init?: RequestInit): Promise<Response>;
}

/** What the bundle's entry passes `serve`: the own structure and each shared one's, by Resource name. */
export interface Structures {
  readonly own?: Schema | undefined;
  readonly shared?: Readonly<Record<string, Schema>> | undefined;
}

/** `env.VM.invoke`, read when an operation is made. */
function invoke(operation: string, args: Record<string, unknown>): unknown {
  const vm = memberOf(memberOf(globalThis, "env"), "VM");
  const call = memberOf(vm, "invoke");
  if (vm === undefined || typeof call !== "function") {
    throw new Error("the platform's host interface (env.VM) is not here: an Application runs on the platform");
  }
  return Reflect.apply(call, vm, [operation, args]);
}

/** One host operation: its answer's `ok`, or the rejection. */
const run: Run = async (operation, args) => settle(await invoke(operation, args));

/**
 * Drizzle's proxy callback for one target: each statement is one host
 * operation, `sql`, which the host classifies (a `query` for a select, an
 * `execute` otherwise: the SDK reads no SQL), its values asked for as text
 * and read as Drizzle's columns expect them.
 */
function callback(target: Readonly<Record<string, unknown>>) {
  return async (sql: string, params: unknown[], method: "all" | "execute"): Promise<{ rows: unknown[] }> => {
    const answer = await invoke("sql", {
      ...target,
      sql,
      params: params.map(encodeParam),
      values: "text",
    });
    const table = tableOf(settle(answer));
    const rows = decodeRows(table.types, table.rows);
    return { rows: method === "all" ? rows : rowsAsObjects(table.columns, rows) };
  };
}

/**
 * Drizzle wraps what the callback throws in its own error (whose message
 * also holds the parameters). A refusal, a failure or an answer the SDK
 * cannot read reaches Application code as itself.
 */
function ownError(error: unknown): unknown {
  let e = error;
  for (let depth = 0; e !== null && typeof e === "object" && depth < 8; depth += 1) {
    if (e instanceof PlatformError) return e;
    e = memberOf(e, "cause");
  }
  return error;
}

/** What `tx.transaction(...)` rejects with: the host has no nesting. */
const NESTED =
  "Transactions cannot be nested: run these statements in the transaction you are in, through its `tx`";

/** The type arguments of Drizzle's classes: a schema, and its relations. */
type Full = Schema;
type Relations = TablesRelationalConfig;
type Relational = RelationalSchemaConfig<Relations>;

/**
 * The `tx` a transaction's callback is given: a Drizzle database whose
 * statements carry the transaction's id. It refuses nesting without asking
 * the host.
 */
class HostTransaction extends PgProxyTransaction<Full, Relations> {
  override async transaction(): Promise<never> {
    throw new Error(NESTED);
  }
}

/** The `N`th parameter of Drizzle's `prepareQuery`, which this class overrides. */
type Argument<N extends 0 | 1 | 2 | 3 | 5 | 6> = Parameters<PgRemoteSession<Full, Relations>["prepareQuery"]>[N];

/** `prepareQuery`'s parameters, with the result mapper typed by the query's own `T`. */
type PrepareArgs<T extends PreparedQueryConfig> = [
  query: Argument<0>,
  fields: Argument<1>,
  name: Argument<2>,
  isResponseInArrayMode: Argument<3>,
  customResultMapper?: (rows: unknown[][]) => T["execute"],
  queryMetadata?: Argument<5>,
  cacheConfig?: Argument<6>,
];

class HostSession extends PgRemoteSession<Full, Relations> {
  readonly hostTarget: Target;
  readonly hostDeclared: DeclaredAccess;
  readonly hostTx: string | undefined;
  readonly hostDialect: PgDialect;
  readonly hostRelational: Relational | undefined;

  /**
   * `target` is the handle's (`{ resource, as }` or `{ own: true, as }`);
   * `declared` its Access level as manifest.ts declares it (`write` on the
   * own database); `tx` the transaction's id, for a session inside one.
   */
  constructor(
    target: Target,
    declared: DeclaredAccess,
    tx: string | undefined,
    dialect: PgDialect,
    relational: Relational | undefined,
  ) {
    super(callback(tx === undefined ? target : freeze({ tx })), dialect, relational);
    this.hostTarget = target;
    this.hostDeclared = declared;
    this.hostTx = tx;
    this.hostDialect = dialect;
    this.hostRelational = relational;
  }

  /** Every argument Drizzle gives goes on to Drizzle's own: only the methods of what it returns are wrapped. */
  override prepareQuery<T extends PreparedQueryConfig>(...args: PrepareArgs<T>): PreparedQuery<T> {
    args[1] = args[1]?.map(({ field, path }) => ({ field: resultField(field), path }));
    const prepared = super.prepareQuery<T>(...args);
    for (const name of ["execute", "all", "values"]) {
      const method: unknown = Reflect.get(prepared, name);
      if (typeof method !== "function") continue;
      Reflect.set(prepared, name, async function (this: unknown, ...given: unknown[]) {
        try {
          const result: unknown = await Reflect.apply(method, this, given);
          return result;
        } catch (error) {
          throw ownError(error);
        }
      });
    }
    return prepared;
  }

  /**
   * Drizzle's `db.transaction(callback, config)` (blackbox/CONTRACT.md,
   * "Transactions: Through the SDK"): `tx.begin` on the handle's target,
   * at `read` when the handle is declared at read or `accessMode` is
   * `read only`, else at `write`; the callback with a `tx` bound to the
   * transaction; then `tx.commit`, or `tx.rollback` when the callback threw
   * or rejected, and then that same error again. The host rolls back on its
   * own whatever a request leaves open.
   */
  override async transaction<T>(
    body: (tx: PgProxyTransaction<Full, Relations>) => Promise<T>,
    config?: PgTransactionConfig,
  ): Promise<T> {
    if (this.hostTx !== undefined) throw new Error(NESTED);
    const readOnly = this.hostDeclared === AccessLevelWords.read || config?.accessMode === "read only";
    const args: Record<string, unknown> = { ...this.hostTarget, access: readOnly ? AccessLevelWords.read : AccessLevelWords.write };
    if (config?.isolationLevel !== undefined) args["isolation"] = config.isolationLevel;
    const id = beginOf(settle(await invoke("tx.begin", args)));
    const session = new HostSession(this.hostTarget, this.hostDeclared, id, this.hostDialect, this.hostRelational);
    const tx = new HostTransaction(this.hostDialect, session, this.hostRelational);
    withoutRawSql(tx);
    let result: T;
    try {
      result = await body(tx);
    } catch (error) {
      try {
        // Whatever the host says, the callback's error is what rejects.
        await invoke("tx.rollback", { tx: id });
      } catch {
        // The host rolls back what the request leaves open.
      }
      throw error;
    }
    settle(await invoke("tx.commit", { tx: id }));
    return result;
  }
}

/** The handles offer no raw SQL (blackbox/CONTRACT.md, "What Application
 * code is given"); the database role is the boundary, this is guidance. */
function withoutRawSql(db: unknown): void {
  Object.defineProperty(db, "execute", { value: undefined });
}

/**
 * A handle: Drizzle's database, and `history` (blackbox/CONTRACT.md,
 * "Reading the Change history"). `history` is in the types of the own
 * database's handles only; on a shared database's it throws without asking
 * the host. A transaction's `tx` is not one of these, so it has none.
 */
class HostDatabase extends PgRemoteDatabase<Full> {
  readonly history: (table: unknown, key?: unknown, options?: unknown) => ReturnType<typeof readHistory>;

  constructor(target: Target, dialect: PgDialect, session: HostSession, relational: Relational | undefined) {
    super(dialect, session, relational);
    if (!("own" in target) || target.own !== true) {
      this.history = async () => { throw new Error(NOT_SHARED); };
      return;
    }
    // Keep the exported objects with the frozen target. TypeScript cannot
    // distinguish separately declared tables of the same shape.
    const exported = new Set<unknown>(Object.values(relational?.fullSchema ?? {}));
    this.history = (table, key, options) => readHistory(run, target, exported, table, key, options);
  }
}

/**
 * A Drizzle database on `target`, typed (at compile time) and related by
 * `schema`; `declared` is its Access level (`read` or `write`).
 */
function database(target: Target, declared: DeclaredAccess, schema: Schema | undefined): HostDatabase {
  const dialect = new HostDialect();
  let relational: Relational | undefined;
  if (schema !== undefined && Object.keys(schema).length > 0) {
    const tables = extractTablesRelationalConfig<Relations>(schema, createTableRelationsHelpers);
    relational = { fullSchema: schema, schema: tables.tables, tableNamesMap: tables.tableNamesMap };
  }
  const frozen = freeze(target);
  const session = new HostSession(frozen, declared, undefined, dialect, relational);
  const db = new HostDatabase(frozen, dialect, session, relational);
  withoutRawSql(db);
  return db;
}

/** What `context` reads of the Application's own and shared structures, and of its Manifest. */
interface Declared {
  readonly own: Schema;
  readonly shared: Readonly<Record<string, Schema>>;
  readonly access: Readonly<Record<string, unknown>>;
}

/** What the User of a request is given: who, and handles on the Resources and the own database as the User. */
interface UserSide {
  enqueue(name: string, payload?: unknown): Promise<string>;
  secret(name: string): { fetch(url: string, init?: RequestInit): Promise<Response> };
  readonly id: string;
  readonly groups: readonly string[];
  db(name: string): HostDatabase;
  ownDb(): HostDatabase;
  ownStorage(): Storage;
  storage(name: string): Storage;
}

/** What the Application is given of itself: the same handles, as the Application. */
interface ApplicationSide {
  db(name: string): HostDatabase;
  ownDb(): HostDatabase;
  ownStorage(): Storage;
  storage(name: string): Storage;
}

/**
 * The context of one request, over the platform's `raw` one. Its public
 * type (`TrustedContext<M>`, types.ts) is narrower than what is built here,
 * and exists only for the compiler of the Application's code.
 */
interface Built {
  user(): UserSide;
  app(): ApplicationSide;
}

function context(raw: RawContext, structures: Declared): Built {
  const databases = new Map<string, HostDatabase>();
  const stores = new Map<string, Storage>();
  const handle = (key: string, target: Target, schema: Schema | undefined, access: DeclaredAccess): HostDatabase => {
    let db = databases.get(key);
    if (db === undefined) {
      db = database(target, access, schema);
      databases.set(key, db);
    }
    return db;
  };
  let userFiles: Storage | undefined;
  let appFiles: Storage | undefined;
  const files = (name: string, as: Actor): Storage => {
    // A call forced past the types still goes to the shared target reader.
    // Never coerce it into a cache hit for a valid name.
    if (typeof name !== "string") return storageHandle({ resource: name, as }, run);
    const key = `${as} storage ${name}`;
    let made = stores.get(key);
    if (made === undefined) {
      made = storageHandle({ resource: name, as }, run);
      stores.set(key, made);
    }
    return made;
  };
  const structureOf = (name: string): Schema | undefined =>
    hasOwn(structures.shared, name) ? structures.shared[name] : undefined;
  // A Resource not declared is `write` here: the host refuses it anyway.
  const accessOf = (name: string): DeclaredAccess =>
    hasOwn(structures.access, name) && memberOf(structures.access[name], "access") === AccessLevelWords.read
      ? AccessLevelWords.read
      : AccessLevelWords.write;
  return freeze({
    user() {
      const who = raw.user();
      return freeze({
        id: who.id,
        groups: who.groups,
        async enqueue(name: string, payload: unknown = null) {
          const payload_json = JSON.stringify(payload);
          if (payload_json === undefined) throw new TypeError("A job payload must be JSON");
          const id = await run("enqueue", { name, payload_json });
          if (typeof id !== "string") throw new Error("The platform refused the job");
          return id;
        },
        secret: (name: string) => freeze({
          async fetch(url: string, init?: RequestInit) {
            return raw.fetchWithSecret(name, url, init).catch(fetchRejection);
          },
        }),
        db: (name: string) =>
          handle(`user resource ${name}`, { resource: name, as: OperationActorWords.user }, structureOf(name), accessOf(name)),
        ownDb: () => handle("user own", { own: true, as: OperationActorWords.user }, structures.own, AccessLevelWords.write),
        ownStorage: () => (userFiles ??= storageHandle({ own: true, as: OperationActorWords.user }, run)),
        storage: (name: string) => files(name, OperationActorWords.user),
      });
    },
    app() {
      return freeze({
        ownDb: () => handle("application own", { own: true, as: OperationActorWords.application }, structures.own, AccessLevelWords.write),
        // Not in the types: code forced past them gets the host's
        // `not-own-database`, not a TypeError.
        db: (name: string) =>
          handle(
            `application resource ${name}`,
            { resource: name, as: OperationActorWords.application },
            structureOf(name),
            accessOf(name),
          ),
        ownStorage: () => (appFiles ??= storageHandle({ own: true, as: OperationActorWords.application }, run)),
        // Not in the types either: the host's `not-own-database`.
        storage: (name: string) => files(name, OperationActorWords.application),
      });
    },
  });
}

/** The response of a refusal that escaped `fetch`. */
function refusedResponse(error: PlatformError): Response {
  // What the host gave as the refusal: `detail` is it, but for a reason this SDK does not know.
  const refusal = PlatformError.is(error, "unknown") ? error.detail.raw : error.detail;
  return new Response(JSON.stringify({ refusal, fix: error.fix }), {
    status: 403,
    headers: { "content-type": "application/json" },
  });
}

// The mark of the wrapper below, so that a second `serve` (a bundle loaded
// twice) does not wrap the wrapper.
const FETCH_WRAPPED = Symbol.for("vm.sdk.fetch");

/**
 * `fetch` of the platform, its rejections made the SDK's: a refusal
 * (`error.refused`, as the platform's glue leaves it) is a `PlatformError` that
 * is `refused`, a failure (`error.failure`) one that is not. Every other rejection, and
 * the `Response` of an allowed call, is left as it is.
 */
function wrapFetch(): void {
  const original = globalThis.fetch;
  if (typeof original !== "function") return;
  const wrappedAlready: unknown = Reflect.get(original, FETCH_WRAPPED);
  if (wrappedAlready === true) return;
  const wrapped = function fetch(input: RequestInfo | URL, init?: RequestInit): Promise<Response> {
    return original.call(globalThis, input, init).catch(fetchRejection);
  };
  Object.defineProperty(wrapped, FETCH_WRAPPED, { value: true });
  Object.defineProperty(globalThis, "fetch", {
    value: wrapped,
    writable: true,
    enumerable: false,
    configurable: true,
  });
}

function fetchRejection(error: unknown): never {
  throw rejectionOf(error) ?? error;
}

/**
 * The handler the platform runs: `app` is what `defineApp` gave,
 * `structures` the own database's schema and each shared database's schema
 * with its relations, by Resource name. Anything else (a number, a plain
 * object, a function) registers no handler: `undefined`, which the load of
 * the bundle refuses as `load-no-handler` (blackbox/CONTRACT.md, "A Version
 * is made only of a bundle that loads: The SDK").
 */
export function serve(app: unknown, structures?: Structures) {
  if (!isApp(app)) return undefined;
  wrapFetch();
  // What manifest.ts declares, read once: a transaction through a handle
  // declared at `read` is begun read-only.
  const resources = memberOf(memberOf(app, "manifest"), "resources");
  const declared: Declared = freeze({
    own: structures?.own ?? {},
    shared: structures?.shared ?? {},
    access: freeze(resources !== null && typeof resources === "object" ? { ...resources } : {}),
  });
  return freeze({
    async job(event: unknown, raw: RawContext): Promise<void> {
      const handler = memberOf(app, "job");
      if (typeof handler !== "function") throw new Error("The Application has no job handler");
      const result: unknown = Reflect.apply(handler, app, [event, context(raw, declared)]);
      await result;
    },
    async fetch(request: Request, raw: RawContext): Promise<unknown> {
      const handler = memberOf(app, "fetch");
      if (typeof handler !== "function") {
        throw new Error("src/index.ts must export default defineApp(manifest, { fetch(request, ctx) { ... } })");
      }
      try {
        return await Reflect.apply(handler, app, [request, context(raw, declared)]);
      } catch (error) {
        if (error instanceof PlatformError && error.refused) return refusedResponse(error);
        throw error;
      }
    },
  });
}
