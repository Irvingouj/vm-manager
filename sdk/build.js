// Builds the SDK (docs/adr/0031): `src/` is compiled by `tsc`, under two
// projects, to the JavaScript and declarations committed beside it.
//
//   - tsconfig.json         the guest code: what an Application's bundle
//                           holds. No Node name is known to it.
//   - tsconfig.tooling.json src/tooling, which runs in Node and sees the few
//                           Node names src/node-shims.d.ts declares.
//
// `node build.js` writes the output; check.js (`npm test`) calls `compile()`
// and fails when the committed files are not what it gives. A source that
// holds types only (`TYPE_ONLY`) is declared by its `.d.ts` and has no
// JavaScript: its empty module is neither written nor shipped.
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import ts from "typescript";

export const here = path.dirname(fileURLToPath(import.meta.url));

/** The two TypeScript projects of the SDK, as files of this folder. */
export const PROJECTS = ["tsconfig.json", "tsconfig.tooling.json"];

/** Sources of types only: their declarations are emitted, their (empty) JavaScript is not. */
export const TYPE_ONLY = ["src/types.ts"];

/** What `ts.createProgram` is given for `project`. */
function programOf(project) {
  const parsed = ts.getParsedCommandLineOfConfigFile(
    path.join(here, project),
    {},
    {
      ...ts.sys,
      onUnRecoverableConfigFileDiagnostic: (d) => {
        throw new Error(ts.flattenDiagnosticMessageText(d.messageText, " "));
      },
    },
  );
  if (parsed === undefined) throw new Error(`sdk/${project} cannot be read`);
  return ts.createProgram({ rootNames: parsed.fileNames, options: parsed.options });
}

/**
 * Compiles every project: `programs` (each with its name), `emitted` (the
 * output path to its text, in memory), and `problems` (what is wrong with
 * the emit itself: a type-only source that has code).
 */
export function compile() {
  const programs = PROJECTS.map((project) => ({ project, program: programOf(project) }));
  const emitted = new Map();
  const problems = [];
  const skipped = new Set(TYPE_ONLY.map((source) => path.join(here, source.replace(/^src\//, "").replace(/\.ts$/, ".js"))));
  for (const { program } of programs) {
    program.emit(undefined, (file, text) => {
      const out = path.resolve(file);
      if (skipped.has(out)) {
        // Only comments and an empty module: nothing to run.
        const code = text.replace(/\/\*[^]*?\*\//g, "").replace(/^\s*\/\/.*$/gm, "").trim();
        if (code !== "export {};") {
          problems.push(`${path.relative(here, out)}: a source named in TYPE_ONLY (build.js) has code to run`);
        }
        return;
      }
      const before = emitted.get(out);
      if (before !== undefined && before !== text) {
        problems.push(`${path.relative(here, out)}: the two projects emit it differently`);
      }
      emitted.set(out, text);
    });
  }
  return { programs, emitted, problems };
}

if (process.argv[1] !== undefined && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const { programs, emitted, problems } = compile();
  const diagnostics = programs.flatMap(({ program }) => ts.getPreEmitDiagnostics(program));
  for (const d of diagnostics) {
    console.error(`${d.file ? `${path.relative(here, d.file.fileName)}: ` : ""}TS${d.code} ${ts.flattenDiagnosticMessageText(d.messageText, " ")}`);
  }
  for (const problem of problems) console.error(problem);
  if (diagnostics.length > 0 || problems.length > 0) process.exit(1);
  for (const [file, text] of emitted) {
    fs.mkdirSync(path.dirname(file), { recursive: true });
    fs.writeFileSync(file, text);
  }
  console.log(`wrote ${emitted.size} files`);
}
