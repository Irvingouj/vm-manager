/** The Drizzle schema of a database: its tables and, for a shared one, its relations. */
type Schema = Record<string, unknown>;
/**
 * What the platform hands `fetch` of the handler (blackbox/CONTRACT.md,
 * "What an Application is handed"): the User of the request in flight.
 */
export interface RawContext {
    user(): {
        readonly id: string;
        readonly groups: readonly string[];
    };
}
/** What the bundle's entry passes `serve`: the own structure and each shared one's, by Resource name. */
export interface Structures {
    readonly own?: Schema | undefined;
    readonly shared?: Readonly<Record<string, Schema>> | undefined;
}
/**
 * The handler the platform runs: `app` is what `defineApp` gave (anything
 * with `fetch(request, ctx)`), `structures` the own database's schema and
 * each shared database's schema with its relations, by Resource name.
 */
export declare function serve(app: unknown, structures?: Structures): Readonly<{
    fetch(request: Request, raw: RawContext): Promise<unknown>;
}>;
export {};
