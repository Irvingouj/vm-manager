/** The esbuild settings of the bundle (docs/research/drizzle-in-the-guest.md, section 1). */
export declare const BUILD: Readonly<{
    bundle: true;
    write: false;
    format: "iife";
    platform: "neutral";
    mainFields: string[];
    conditions: string[];
    target: "es2022";
    treeShaking: true;
    legalComments: "none";
    charset: "utf8";
    logLevel: "silent";
}>;
/** One error of esbuild, as the tooling reports it. */
export interface BuildProblem {
    readonly file: string | null;
    readonly line: number | null;
    readonly message: string;
}
/** What `bundleProject` answers: the script, or why the project does not build. */
export type BundleResult = {
    readonly bundle: string;
} | {
    readonly error: {
        readonly reason: "build-failed";
        readonly message: string;
        readonly errors: readonly BuildProblem[];
    };
};
/** The Resources with a structure: directories of resources/ holding a schema.ts, in name order. */
export declare function structuredResources(project: string): string[];
/** The entry module's source, its imports relative to the project directory. */
export declare function entrySource(project: string): string;
/**
 * Builds the project in `project`. Answers `{ bundle }` (the script's text)
 * or `{ error }` (`{ reason: "build-failed", message, errors: [{ file, line, message }] }`).
 * `minify` is for measuring; the tooling's command does not minify. With
 * `map`, the bundle's source map is written to that file (blackbox/CONTRACT.md,
 * "A Version is made only of a bundle that loads: The SDK"): the bundle is
 * the same text, with no comment that names the map, and its `sources` are
 * the project's files relative to the project.
 */
export declare function bundleProject(project: string, { minify, map }?: {
    minify?: boolean;
    map?: string;
}): Promise<BundleResult>;
