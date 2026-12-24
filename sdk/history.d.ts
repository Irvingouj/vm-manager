import { PgTable } from "drizzle-orm/pg-core";
import type { Run } from "./storage.js";
import type { Change } from "./types.js";
import { type OperationActor } from "./vocabulary.js";
/** The own database, as a host operation's target. */
export type OwnTarget = {
    readonly own: true;
    readonly as: OperationActor;
};
/** What `history` forced onto a shared database's handle throws. */
export declare const NOT_SHARED = "Change history is kept only in the own database: call history(...) on ctx.user().ownDb() or ctx.app().ownDb()";
/**
 * `history(table, key?, options?)` through `run(operation, args)`, which
 * makes one host operation and gives what it answered (`settle`d), on
 * `target` (`{ own: true, as }`). Arguments are checked before anything is
 * sent.
 */
export declare function readHistory(run: Run, target: OwnTarget, exports: ReadonlySet<unknown>, table: unknown, key: unknown, options: unknown): Promise<Change<PgTable>[]>;
