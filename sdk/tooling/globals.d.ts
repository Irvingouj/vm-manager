/** The text of globals.d.ts, made from TypeScript's library and the two files beside this script. */
export declare function declarations(): string;
/** The global value names `text` (a declarations file) declares at the top level, sorted, each once. */
export declare function declaredNames(text: string): string[];
/** What `globals` prints: the names sdk/globals.d.ts declares, or with `--declarations` the file made again. */
export declare function globals(args: string[]): string;
