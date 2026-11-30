import type { Storage } from "./types.js";
/** One host operation: its answer's `ok`, or the rejection `Refused` or `OperationFailed`. */
export type Run = (operation: string, args: Record<string, unknown>) => Promise<unknown>;
/**
 * The handle of the Storage Resource `name`, as `as`. `run(operation,
 * args)` makes one host operation and answers its `ok`, or rejects with
 * `Refused` or `OperationFailed`.
 */
export declare function storageHandle(name: string, as: "user" | "application", run: Run): Storage;
