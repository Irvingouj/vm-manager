import type { Storage } from "./types.js";
import type { OperationActor } from "./vocabulary.js";
/** One host operation: its answer's `ok`, or the rejection, a `PlatformError`. */
export type Run = (operation: string, args: Record<string, unknown>) => Promise<unknown>;
/**
 * The handle of a shared Resource or private files. `run(operation,
 * args)` makes one host operation and answers its `ok`, or rejects with
 * a `PlatformError`.
 */
export declare function storageHandle(scope: {
    resource: string;
    as: OperationActor;
} | {
    own: true;
    as: OperationActor;
}, run: Run): Storage;
