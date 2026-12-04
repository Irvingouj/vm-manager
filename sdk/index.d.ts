import type { App, Handlers, Manifest, StaticFiles } from "./types.js";
export type * from "./types.js";
export { PlatformError } from "./errors.js";
/**
 * The Manifest. Its argument must be a plain literal: the platform reads it
 * from manifest.ts without running any code. At run time it is the value
 * itself. Write the argument as a plain literal: the platform reads
 * manifest.ts without running it.
 */
export declare function defineManifest<const M extends Manifest>(manifest: M & NoOtherStaticMember<M>): M;
/**
 * A `static` with a member the platform does not know is a compile error
 * (a literal passed for a type parameter is not checked for extra members).
 */
type NoOtherStaticMember<M> = M extends {
    readonly static: infer S;
} ? Exclude<keyof S, keyof StaticFiles> extends never ? unknown : {
    readonly static: never;
} : unknown;
/** The Application: its Manifest and its `fetch(request, ctx)`. */
export declare function defineApp<const M extends Manifest>(manifest: M, handlers: Handlers<M>): App<M>;
