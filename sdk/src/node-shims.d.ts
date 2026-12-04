// The few parts of Node the build-side tooling (src/tooling, and only it:
// tsconfig.tooling.json) uses, declared here because
// the workspace does not install `@types/node` (the SDK's compile has
// `types: []`, so that nothing but what is listed is known). Each is the
// signature Node documents; a name used in the tooling and not declared here
// fails the compile.

declare module "node:fs" {
  export function existsSync(path: string): boolean;
  export function statSync(path: string): { isDirectory(): boolean };
  export function readdirSync(path: string): string[];
  export function readFileSync(path: string, encoding: "utf8"): string;
  export function writeFileSync(path: string, text: string): void;
}

declare module "node:module" {
  /** A source map's origin of a place of the generated code, every number from 1; empty when the map has none. */
  export interface SourceOrigin {
    readonly fileName?: string;
    readonly lineNumber?: number;
    readonly columnNumber?: number;
  }
  /** The mapping at or before a place of the generated code, every number from 0; empty when the map has none. */
  export interface SourceEntry {
    readonly generatedLine?: number;
    readonly generatedColumn?: number;
    readonly originalSource?: string;
    readonly originalLine?: number;
    readonly originalColumn?: number;
  }
  export class SourceMap {
    constructor(payload: unknown);
    findOrigin(lineNumber: number, columnNumber: number): SourceOrigin;
    findEntry(lineOffset: number, columnOffset: number): SourceEntry;
  }
}

declare module "node:path" {
  const path: {
    join(...parts: string[]): string;
    resolve(...parts: string[]): string;
    dirname(path: string): string;
  };
  export default path;
}

declare module "node:url" {
  export function fileURLToPath(url: string | URL): string;
}

declare const process: {
  readonly argv: string[];
  exitCode: number | string | null | undefined;
  readonly stdout: { write(text: string): unknown };
  readonly stderr: { write(text: string): unknown };
};
