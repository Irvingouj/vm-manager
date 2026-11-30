// The SDK's own check, run by `npm test` (docs/adr/0031): the SDK is one
// TypeScript program, `src/`, compiled to the files the package ships.
//
//   1. `src/` compiles under both projects (`tsconfig.json` for the guest
//      code, `tsconfig.tooling.json` for the Node-side tooling), strict and
//      with the stricter flags they name, with no diagnostic at all.
//   2. What `tsc` emits from `src/` is, file for file, what is committed
//      (build.js), and no other generated-looking file is there.
//   3. `src/` holds the casts, `any`, and loose types that `boundaries.json`
//      counts, and no other: an `as` (but `as const`), a `<T>` assertion, a
//      `!`, an `any`, an expression the compiler types as `any` (unless it
//      goes straight to a place typed `unknown`), a `Function`, `object` or
//      `{}` type, a compiler directive that silences an error.
//   4. The declarations compile with nothing skipped (the projects that use
//      them skip library checks), and the modules load.
//   5. A bundle made by the tooling, evaluated, has the errors by their
//      names: esbuild must not rename the classes.
//
// Behaviour is tested from outside, in blackbox/.
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import vm from "node:vm";
import ts from "typescript";
import { compile, here } from "./build.js";

const problems = [];

const say = (d) => {
  const where = d.file ? `${path.relative(here, d.file.fileName)}: ` : "";
  return `${where}TS${d.code} ${ts.flattenDiagnosticMessageText(d.messageText, " ")}`;
};

// 1. No diagnostic.
const { programs, emitted, problems: emitProblems } = compile();
problems.push(...emitProblems);
for (const { project, program } of programs) {
  for (const d of ts.getPreEmitDiagnostics(program)) {
    if (!d.file?.fileName.includes("/node_modules/")) problems.push(`${project}: ${say(d)}`);
  }
}

// 2. The emitted files are the committed ones, and there are no others.
for (const [file, text] of emitted) {
  const name = path.relative(here, file);
  if (!fs.existsSync(file)) {
    problems.push(`${name} is generated from src/ and is not committed: run \`node sdk/build.js\``);
  } else if (fs.readFileSync(file, "utf8") !== text) {
    problems.push(
      `${name} differs from what tsc makes of src/: it is generated, edit src/ and run \`node sdk/build.js\``,
    );
  }
}
// What is in sdk/ and sdk/tooling/ as JavaScript or declarations and is not
// what the compiler emitted is a file left behind, or written by hand.
const OWN = new Set(["check.js", "build.js", "check-own-structure.d.ts"]);
for (const folder of [here, path.join(here, "tooling")]) {
  if (!fs.existsSync(folder)) continue;
  for (const name of fs.readdirSync(folder)) {
    const file = path.join(folder, name);
    if (!/\.(js|d\.ts)$/.test(name) || !fs.statSync(file).isFile()) continue;
    if (!emitted.has(file) && !(folder === here && OWN.has(name))) {
      problems.push(`${path.relative(here, file)} is not what tsc emits from src/: a stale or hand-written file; remove it`);
    }
  }
}

// 3. The counted casts and loose types.
const counts = {};
const count = (file, kind) => {
  const name = path.relative(here, file);
  counts[name] ??= {};
  counts[name][kind] = (counts[name][kind] ?? 0) + 1;
};
const sources = new Set();
for (const { program } of programs) {
  const checker = program.getTypeChecker();
  for (const source of program.getSourceFiles()) {
    if (!source.fileName.startsWith(path.join(here, "src") + path.sep) || source.isDeclarationFile) continue;
    if (sources.has(source.fileName)) continue;
    sources.add(source.fileName);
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
      } else if (node.kind === ts.SyntaxKind.ObjectKeyword) {
        count(source.fileName, "object");
      } else if (ts.isTypeLiteralNode(node) && node.members.length === 0) {
        count(source.fileName, "{}");
      } else if (ts.isTypeReferenceNode(node) && node.typeName.getText(source) === "Function") {
        count(source.fileName, "Function");
      }
      // An expression the compiler types as `any` (a result of JSON.parse,
      // Reflect.get, a library's loose signature) is allowed only where the
      // place it goes to is typed `unknown`, which is where it is checked.
      if (isValueExpression(node)) {
        const type = checker.getTypeAtLocation(node);
        if ((type.flags & ts.TypeFlags.Any) !== 0 && !goesToUnknown(checker, node)) {
          count(source.fileName, "any-typed");
          if (process.env.SHOW_ANY) console.log(`${path.relative(here, source.fileName)}:${source.getLineAndCharacterOfPosition(node.getStart()).line + 1} ${node.getText().slice(0, 60)}`);
        }
      }
      ts.forEachChild(node, visit);
    };
    visit(source);
    for (const _ of source.text.matchAll(/@ts-(?:ignore|expect-error|nocheck)/g)) count(source.fileName, "directive");
  }
}
/** Whether `node` is an expression whose value is computed (not a name in a type or a declaration). */
function isValueExpression(node) {
  if (!ts.isExpression(node) || ts.isOmittedExpression(node) || ts.isLiteralExpression(node)) return false;
  if (!ts.isIdentifier(node)) return true;
  const parent = node.parent;
  if (ts.isTypePredicateNode(parent)) return false;
  if (parent.name === node || parent.propertyName === node) return false;
  if (ts.isTypeReferenceNode(parent) || ts.isQualifiedName(parent) || ts.isTypeQueryNode(parent)) return false;
  if (ts.isPropertyAccessExpression(parent)) return parent.expression === node;
  if (ts.isPropertyAssignment(parent) || ts.isLabeledStatement(parent)) return parent.name !== node;
  if (ts.isBindingElement(parent) || ts.isParameter(parent) || ts.isImportClause(parent)) return false;
  return true;
}

/** Whether an `any` expression is given at once to a place typed `unknown`. */
function goesToUnknown(checker, node) {
  const parent = node.parent;
  if (ts.isParenthesizedExpression(parent) || ts.isAwaitExpression(parent)) return goesToUnknown(checker, parent);
  const contextual = checker.getContextualType(node);
  return contextual !== undefined && (contextual.flags & ts.TypeFlags.Unknown) !== 0;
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
const declared = ts.createProgram([path.join(here, "index.d.ts"), path.join(here, "runtime.d.ts")], {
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
const { bundleProject } = await import("./tooling/bundle.js");

// 5. A bundle, evaluated: the platform's own words are what a deployed
// Application sees. A throwaway project beside this file (so that it finds
// the workspace's node_modules) holds an Application that makes the SDK's
// errors out of what the platform's `fetch` rejects with, and tells what
// it sees of them.
const project = fs.mkdtempSync(path.join(here, ".check-bundle-"));
try {
  fs.mkdirSync(path.join(project, "src"));
  fs.writeFileSync(
    path.join(project, "src", "index.ts"),
    `import { defineApp, defineManifest, OperationFailed, Refused } from "@vm/sdk";
const manifest = defineManifest({ resources: {} });
async function seen(what: unknown) {
  try {
    await fetch("https://example.invalid/" + String(what));
    return null;
  } catch (e) {
    const error = e as Error;
    return {
      name: error.name,
      constructor: error.constructor.name,
      isRefused: error instanceof Refused,
      isFailed: error instanceof OperationFailed,
      isError: error instanceof Error,
    };
  }
}
export default defineApp(manifest, {
  async fetch() {
    return Response.json({
      classes: [Refused.name, OperationFailed.name],
      refused: await seen("refused"),
      failed: await seen("failed"),
    });
  },
});
`,
  );
  const built = await bundleProject(project);
  if ("error" in built) {
    problems.push(`bundle: the check's own project does not build: ${built.error.message}`);
  } else {
    const sandbox = {
      Response, Request, URL, TextDecoder, TextEncoder, ReadableStream, Blob, Headers, console,
      fetch: async (url) => {
        if (String(url).endsWith("refused")) throw { refused: { refusal: { reason: "not-declared" }, fix: "declare it" } };
        throw { failure: { kind: "limit", limit: "time" } };
      },
    };
    sandbox.globalThis = sandbox;
    vm.runInNewContext(built.bundle, sandbox);
    const answer = await sandbox.default.fetch(new Request("http://example.invalid/"), {
      user: () => ({ id: "u", groups: [] }),
    });
    const said = await answer.json();
    const want = {
      classes: ["Refused", "OperationFailed"],
      refused: { name: "Refused", constructor: "Refused", isRefused: true, isFailed: false, isError: true },
      failed: { name: "OperationFailed", constructor: "OperationFailed", isRefused: false, isFailed: true, isError: true },
    };
    if (JSON.stringify(said) !== JSON.stringify(want)) {
      problems.push(`bundle: the errors in a deployed bundle are ${JSON.stringify(said)}, wanted ${JSON.stringify(want)}`);
    }
  }
} finally {
  fs.rmSync(project, { recursive: true, force: true });
}

for (const p of problems) console.log(p);
if (problems.length > 0) {
  process.exitCode = 1;
} else {
  console.log(
    `ok    @vm/sdk: src/ compiles with no diagnostic, the committed output is what tsc makes (${emitted.size} files), the casts are the counted ones, modules load, a bundle keeps the errors' names`,
  );
}
