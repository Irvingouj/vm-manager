import type { UserIdentity } from "./types.js";
/** The Drizzle schema of a database: its tables and, for a shared one, its relations. */
type Schema = Record<string, unknown>;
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
/**
 * The handler the platform runs: `app` is what `defineApp` gave,
 * `structures` the own database's schema and each shared database's schema
 * with its relations, by Resource name. Anything else (a number, a plain
 * object, a function) registers no handler: `undefined`, which the load of
 * the bundle refuses as `load-no-handler` (blackbox/CONTRACT.md, "A Version
 * is made only of a bundle that loads: The SDK").
 */
export declare function serve(app: unknown, structures?: Structures): Readonly<{
    job(event: unknown, raw: RawContext): Promise<void>;
    fetch(request: Request, raw: RawContext): Promise<unknown>;
}> | undefined;
export {};
