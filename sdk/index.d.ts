import type { App, Handlers, Manifest } from "./types.js";
export type * from "./types.js";
export { OperationFailed, Refused } from "./errors.js";
/**
 * The Manifest. Its argument must be a plain literal: the platform reads it
 * from manifest.ts without running any code. At run time it is the value
 * itself. Write the argument as a plain literal: the platform reads
 * manifest.ts without running it.
 */
export declare function defineManifest<const M extends Manifest>(manifest: M): M;
/** The Application: its Manifest and its `fetch(request, ctx)`. */
export declare function defineApp<const M extends Manifest>(manifest: M, handlers: Handlers<M>): App<M>;
