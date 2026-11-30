// The SDK's own check, run by `npm test` (docs/adr/0031): the SDK is one
// TypeScript program, `src/`, compiled to the files the package ships.
//
//   1. `src/` compiles under `tsconfig.json` (strict, and the stricter flags
//      it names) with no diagnostic at all.
//   2. What `tsc` emits from `src/` is, file for file, what is committed:
//      the package's JavaScript and declarations are generated, never edited.
//   3. `src/` holds the casts and the `any` that `boundaries.json` counts,
//      and no other: an `as` (but `as const`), a `<T>` assertion, a `!`, an
//      `any`, a compiler directive that silences an error.
//   4. The declarations compile with nothing skipped (the projects that use
//      them skip library checks), and the modules load.
//
// Behaviour is tested from outside, in blackbox/.
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import ts from "typescript";

const here = path.dirname(fileURLToPath(import.meta.url));
const problems = [];

const parsed = ts.getParsedCommandLineOfConfigFile(
  path.join(here, "tsconfig.json"),
  {},
  {
    ...ts.sys,
    onUnRecoverableConfigFileDiagnostic: (d) => {
      throw new Error(ts.flattenDiagnosticMessageText(d.messageText, " "));
    },
  },
);
if (parsed === undefined) throw new Error("sdk/tsconfig.json cannot be read");
const program = ts.createProgram({ rootNames: parsed.fileNames, options: parsed.options });

const say = (d) => {
  const where = d.file ? `${path.relative(here, d.file.fileName)}: ` : "";
  return `${where}TS${d.code} ${ts.flattenDiagnosticMessageText(d.messageText, " ")}`;
};

// 1. No diagnostic.
const diagnostics = ts.getPreEmitDiagnostics(program).filter((d) => !d.file?.fileName.includes("/node_modules/"));
for (const d of diagnostics) problems.push(say(d));

// 2. The emitted files are the committed ones.
const emitted = new Map();
program.emit(undefined, (file, text) => {
  emitted.set(path.resolve(file), text);
});
for (const [file, text] of emitted) {
  const name = path.relative(here, file);
  if (!fs.existsSync(file)) {
    problems.push(`${name} is generated from src/ and is not committed: run \`npx tsc -p sdk/tsconfig.json\``);
  } else if (fs.readFileSync(file, "utf8") !== text) {
    problems.push(
      `${name} differs from what tsc makes of src/: it is generated, edit src/ and run \`npx tsc -p sdk/tsconfig.json\``,
    );
  }
}

// 3. The counted casts.
const counts = {};
const count = (file, kind) => {
  const name = path.relative(here, file);
  counts[name] ??= {};
  counts[name][kind] = (counts[name][kind] ?? 0) + 1;
};
for (const source of program.getSourceFiles()) {
  if (!source.fileName.startsWith(path.join(here, "src") + path.sep) || source.isDeclarationFile) continue;
  const visit = (node) => {
    if (ts.isAsExpression(node)) {
      const isConst = ts.isTypeReferenceNode(node.type) && node.type.typeName.getText(source) === "const";
      if (!isConst) count(source.fileName, "as");
    } else if (ts.isTypeAssertionExpression(node)) {
      count(source.fileName, "as");
    } else if (ts.isNonNullExpression(node)) {
      count(source.fileName, "non-null");
    } else if (node.kind === ts.SyntaxKind.AnyKeyword) {
      count(source.fileName, "any");
    }
    ts.forEachChild(node, visit);
  };
  visit(source);
  for (const _ of source.text.matchAll(/@ts-(?:ignore|expect-error|nocheck)/g)) count(source.fileName, "directive");
}
const allowed = JSON.parse(fs.readFileSync(path.join(here, "boundaries.json"), "utf8")).boundaries;
for (const name of new Set([...Object.keys(counts), ...Object.keys(allowed)])) {
  for (const kind of new Set([...Object.keys(counts[name] ?? {}), ...Object.keys(allowed[name] ?? {})])) {
    const found = counts[name]?.[kind] ?? 0;
    const counted = allowed[name]?.[kind] ?? 0;
    if (found !== counted) {
      problems.push(
        `${name}: ${found} \`${kind}\`, boundaries.json counts ${counted}: a cast is a named boundary where the host hands over an untyped value; add one only with its comment, and count it`,
      );
    }
  }
}

// 4. The declarations compile with nothing skipped, and the modules load.
const declared = ts.createProgram([path.join(here, "index.d.ts")], {
  strict: true,
  noEmit: true,
  skipLibCheck: false,
  target: ts.ScriptTarget.ES2022,
  module: ts.ModuleKind.ESNext,
  moduleResolution: ts.ModuleResolutionKind.Bundler,
  lib: ["lib.es2022.d.ts", "lib.dom.d.ts"],
  types: [],
  // An own structure of no tables stands in for a project's src/db/schema.ts.
  paths: { "@vm/own-structure": [path.join(here, "check-own-structure.d.ts")] },
});
for (const d of ts.getPreEmitDiagnostics(declared)) {
  if (!d.file?.fileName.includes("/node_modules/")) problems.push(`declarations: ${say(d)}`);
}

await import("./index.js");
await import("./runtime.js");
await import("./tooling/manifest.js");
await import("./tooling/bundle.js");

for (const p of problems) console.log(p);
if (problems.length > 0) {
  process.exitCode = 1;
} else {
  console.log(
    `ok    @vm/sdk: src/ compiles with no diagnostic, the committed output is what tsc makes (${emitted.size} files), the casts are the counted ones, modules load`,
  );
}
