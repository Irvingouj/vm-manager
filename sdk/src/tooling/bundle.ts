// `bundle`: builds a project into the one classic script the platform runs
// (blackbox/CONTRACT.md, "The SDK: The tooling" and "What an Application is
// handed"). esbuild bundles an entry that brings together the Application
// (src/index.ts), its structures (the own schema, each Resource's schema and
// relations) and the SDK's runtime, and registers the handler as
// globalThis.default. Nothing is type-checked: that is tsc's job.

import { existsSync, readdirSync, statSync, writeFileSync } from "node:fs";
import path from "node:path";
import { build, type BuildFailure } from "esbuild";
import { isList, memberOf } from "../values.js";

/** The esbuild settings of the bundle (docs/research/drizzle-in-the-guest.md, section 1). */
export const BUILD = Object.freeze({
  bundle: true,
  write: false,
  format: "iife",
  platform: "neutral",
  mainFields: ["module", "main"],
  conditions: ["import", "default"],
  target: "es2022",
  treeShaking: true,
  legalComments: "none",
  charset: "utf8",
  logLevel: "silent",
});

/** One error of esbuild, as the tooling reports it. */
export interface BuildProblem {
  readonly file: string | null;
  readonly line: number | null;
  readonly message: string;
}

/** What `bundleProject` answers: the script, or why the project does not build. */
export type BundleResult =
  | { readonly bundle: string }
  | {
      readonly error: {
        readonly reason: "build-failed";
        readonly message: string;
        readonly errors: readonly BuildProblem[];
      };
    };

/** Whether what `build` threw is esbuild's own failure, which lists its errors. */
function isBuildFailure(failure: unknown): failure is BuildFailure {
  return isList(memberOf(failure, "errors"));
}

/** The Resources with a structure: directories of resources/ holding a schema.ts, in name order. */
export function structuredResources(project: string): string[] {
  const dir = path.join(project, "resources");
  if (!existsSync(dir)) return [];
  return readdirSync(dir)
    .filter((name) => {
      const full = path.join(dir, name);
      return statSync(full).isDirectory() && existsSync(path.join(full, "schema.ts"));
    })
    .sort();
}

/** The entry module's source, its imports relative to the project directory. */
export function entrySource(project: string): string {
  const lines = ['import app from "./src/index.ts";', 'import { serve } from "@vm/sdk/runtime";'];
  if (existsSync(path.join(project, "src", "db", "schema.ts"))) {
    lines.push('import * as own from "./src/db/schema.ts";');
  } else {
    lines.push("const own = {};");
  }
  const shared: string[] = [];
  structuredResources(project).forEach((name, index) => {
    const at = (file: string): string => JSON.stringify(`./resources/${name}/${file}`);
    lines.push(`import * as schema${index} from ${at("schema.ts")};`);
    if (existsSync(path.join(project, "resources", name, "relations.ts"))) {
      lines.push(`import * as relations${index} from ${at("relations.ts")};`);
      shared.push(`${JSON.stringify(name)}: { ...schema${index}, ...relations${index} }`);
    } else {
      shared.push(`${JSON.stringify(name)}: { ...schema${index} }`);
    }
  });
  lines.push(`globalThis.default = serve(app, { own: { ...own }, shared: { ${shared.join(", ")} } });`);
  return `${lines.join("\n")}\n`;
}

/**
 * Builds the project in `project`. Answers `{ bundle }` (the script's text)
 * or `{ error }` (`{ reason: "build-failed", message, errors: [{ file, line, message }] }`).
 * `minify` is for measuring; the tooling's command does not minify. With
 * `map`, the bundle's source map is written to that file (blackbox/CONTRACT.md,
 * "A Version is made only of a bundle that loads: The SDK"): the bundle is
 * the same text, with no comment that names the map, and its `sources` are
 * the project's files relative to the project.
 */
export async function bundleProject(
  project: string,
  { minify = false, map }: { minify?: boolean; map?: string } = {},
): Promise<BundleResult> {
  const root = path.resolve(project);
  const tsconfig = path.join(root, "tsconfig.json");
  try {
    const result = await build({
      ...BUILD,
      minify,
      ...(map === undefined ? {} : { sourcemap: "external" as const, outfile: path.join(root, "vm-bundle.js") }),
      absWorkingDir: root,
      ...(existsSync(tsconfig) ? { tsconfig } : {}),
      stdin: {
        contents: entrySource(root),
        resolveDir: root,
        sourcefile: "vm-entry.js",
        loader: "js",
      },
    });
    const files = result.outputFiles ?? [];
    const output = files.find((file) => !file.path.endsWith(".map"));
    if (output === undefined) throw new Error("esbuild gave no output");
    if (map !== undefined) {
      const written = files.find((file) => file.path.endsWith(".map"));
      if (written === undefined) throw new Error("esbuild gave no source map");
      writeFileSync(map, written.text);
    }
    return { bundle: output.text };
  } catch (failure) {
    if (!isBuildFailure(failure)) throw failure;
    const errors = failure.errors.map((e): BuildProblem => ({
      file: e.location?.file ?? null,
      line: e.location?.line ?? null,
      message: e.text,
    }));
    const first = errors[0];
    const where = first?.file ? `${first.file}${first.line ? `:${first.line}` : ""}: ` : "";
    return {
      error: {
        reason: "build-failed",
        message: `The project does not build (${errors.length} error${errors.length === 1 ? "" : "s"}): ${where}${first?.message ?? "esbuild failed"}`,
        errors,
      },
    };
  }
}
