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
//   6. What the host's own writers make (wire-samples.json) is read by wire.js.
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
// The template and the fixture projects are written with the SDK: what they
// cast is counted the same way, by syntax alone (a project is compiled by its
// own tests). The template has none; a fixture counts the ones that force a
// call past the types on purpose, each file with its reason (`projects`).
const root = path.resolve(here, "..");
function tsFilesUnder(folder) {
  const found = [];
  if (!fs.existsSync(folder)) return found;
  for (const entry of fs.readdirSync(folder, { withFileTypes: true })) {
    const full = path.join(folder, entry.name);
    if (entry.isDirectory()) {
      if (entry.name !== "node_modules" && !entry.name.startsWith(".")) found.push(...tsFilesUnder(full));
    } else if (entry.name.endsWith(".ts")) {
      found.push(full);
    }
  }
  return found;
}
const projectCounts = {};
for (const file of [
  ...tsFilesUnder(path.join(root, "crates", "vibe", "template")),
  ...tsFilesUnder(path.join(root, "blackbox", "fixtures", "sdk")),
]) {
  const source = ts.createSourceFile(file, fs.readFileSync(file, "utf8"), ts.ScriptTarget.Latest, true);
  const name = path.relative(root, file);
  const bump = (kind) => {
    projectCounts[name] ??= {};
    projectCounts[name][kind] = (projectCounts[name][kind] ?? 0) + 1;
  };
  const visit = (node) => {
    if (ts.isAsExpression(node)) {
      const isConst = ts.isTypeReferenceNode(node.type) && node.type.typeName.getText(source) === "const";
      if (!isConst) bump("as");
    } else if (ts.isTypeAssertionExpression(node)) {
      bump("as");
    } else if (ts.isNonNullExpression(node)) {
      bump("non-null");
    } else if (node.kind === ts.SyntaxKind.AnyKeyword) {
      bump("any");
    }
    ts.forEachChild(node, visit);
  };
  visit(source);
  for (const _ of source.text.matchAll(/@ts-(?:ignore|expect-error|nocheck)/g)) bump("directive");
}

const table = JSON.parse(fs.readFileSync(path.join(here, "boundaries.json"), "utf8"));
const allowed = table.boundaries;
const compare = (found, counted, why) => {
  for (const name of new Set([...Object.keys(found), ...Object.keys(counted)])) {
    for (const kind of new Set([...Object.keys(found[name] ?? {}), ...Object.keys(counted[name] ?? {})])) {
      if (kind === "why") continue;
      const have = found[name]?.[kind] ?? 0;
      const want = counted[name]?.[kind] ?? 0;
      if (have !== want) {
        problems.push(`${name}: ${have} \`${kind}\`, boundaries.json counts ${want}: ${why}`);
      }
    }
    if (counted[name] !== undefined && typeof counted[name].why !== "string") {
      problems.push(`${name}: boundaries.json counts casts here and gives no \`why\``);
    }
  }
};
compare(counts, allowed, "a cast is a named boundary where the host hands over an untyped value; add one only with its comment, and count it");
compare(projectCounts, table.projects, "a project's cast is counted with its reason in `projects`: it forces a call past the types on purpose, or it is removed");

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
    `import { defineApp, defineManifest, PlatformError } from "@vm/sdk";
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
      isPlatformError: error instanceof PlatformError,
      isError: error instanceof Error,
      is: PlatformError.is(error, "host-not-listed") ? "host-not-listed" : PlatformError.is(error, "limit") ? "limit" : null,
    };
  }
}
export default defineApp(manifest, {
  async fetch() {
    return Response.json({
      className: PlatformError.name,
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
        if (String(url).endsWith("refused")) throw { refused: { refusal: { reason: "host-not-listed", host: "example.invalid" }, fix: "ask" } };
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
      className: "PlatformError",
      refused: { name: "PlatformError", constructor: "PlatformError", isPlatformError: true, isError: true, is: "host-not-listed" },
      failed: { name: "PlatformError", constructor: "PlatformError", isPlatformError: true, isError: true, is: "limit" },
    };
    if (JSON.stringify(said) !== JSON.stringify(want)) {
      problems.push(`bundle: the errors in a deployed bundle are ${JSON.stringify(said)}, wanted ${JSON.stringify(want)}`);
    }
  }
} finally {
  fs.rmSync(project, { recursive: true, force: true });
}

// 6. What the host's own writers make (sdk/wire-samples.json, written by
// crates/vibe/src/gateway/wire_samples.rs, which a host test holds to them)
// is read by wire.js: every sample parses, a refusal's code is its reason, a
// failure's its kind, and every refusal reason has a sample.
{
  const wire = await import("./wire.js");
  const vocabulary = await import("./vocabulary.js");
  const samples = JSON.parse(fs.readFileSync(path.join(here, "wire-samples.json"), "utf8"));
  const attempt = (what, make) => {
    try {
      return make();
    } catch (error) {
      problems.push(`wire-samples.json, ${what}: wire.js cannot read what the host writes: ${error instanceof Error ? error.message : String(error)}`);
      return undefined;
    }
  };
  for (const [i, sample] of samples.tables.entries()) {
    const table = attempt(`tables[${i}]`, () => wire.tableOf(sample.ok));
    if (table !== undefined && table.rows.some((row) => row.length !== table.columns.length)) problems.push(`tables[${i}]: a row is not as wide as its columns`);
  }
  const reasons = new Set();
  for (const [i, sample] of samples.refusals.entries()) {
    const error = attempt(`refusals[${i}]`, () => wire.refusedOf(sample));
    if (error === undefined) continue;
    reasons.add(sample.refusal.reason);
    if (error.code !== sample.refusal.reason || !error.refused) problems.push(`refusals[${i}]: read as the code ${error.code}, not ${sample.refusal.reason}`);
    if (JSON.stringify(Object.entries(error.detail).sort()) !== JSON.stringify(Object.entries(sample.refusal).sort())) {
      problems.push(`refusals[${i}]: the detail is not the refusal as the host wrote it`);
    }
  }
  for (const reason of vocabulary.REFUSAL_REASONS) {
    if (!reasons.has(reason)) problems.push(`wire-samples.json has no refusal of the reason ${reason}: add one to gateway/wire_samples.rs`);
  }
  for (const [i, sample] of samples.failures.entries()) {
    const error = attempt(`failures[${i}]`, () => wire.failedOf(sample));
    if (error !== undefined && (error.code !== sample.kind || error.refused)) problems.push(`failures[${i}]: read as the code ${error.code}, not ${sample.kind}`);
  }
  for (const [i, sample] of samples.infos.entries()) attempt(`infos[${i}]`, () => wire.infoOf(sample));
  for (const [i, sample] of samples.heads.entries()) {
    // `storage.head`: a file's metadata, or null.
    if (sample.ok !== null) attempt(`heads[${i}]`, () => wire.infoOf(sample.ok));
  }
  for (const [i, sample] of samples.files.entries()) {
    // `storage.get`: the glue turns the marker `{ $stream: id }` into the stream it names.
    attempt(`files[${i}]`, () => wire.fileOf({ ...sample, body: new ReadableStream() }));
    if (typeof sample.body?.$stream !== "number") problems.push(`files[${i}]: the body is not the marker { $stream: id }`);
  }
  for (const [i, sample] of samples.lists.entries()) attempt(`lists[${i}]`, () => wire.listOf(sample.ok));
  for (const [i, sample] of samples.histories.entries()) {
    const history = attempt(`histories[${i}]`, () => wire.historyOf(sample.ok));
    if (history !== undefined) {
      const kinds = new Set(history.changes.map((change) => change.kind));
      const words = new Set(history.changes.flatMap((change) => (change.kind === "structure" ? [change.structure.change] : [])));
      for (const kind of ["insert", "update", "delete", "structure"]) if (!kinds.has(kind)) problems.push(`histories[${i}]: no change of kind ${kind}`);
      for (const word of vocabulary.STRUCTURE_WORDS) if (!words.has(word)) problems.push(`histories[${i}]: no change of structure ${word}`);
    }
  }
  for (const [i, sample] of samples.begins.entries()) {
    if (typeof sample.ok?.tx !== "string") problems.push(`begins[${i}]: the answer of tx.begin has no tx that is a text`);
  }
  for (const [i, sample] of [...samples.deletes, ...samples.whoami, ...samples.fetches].entries()) {
    if (sample.ok === null || typeof sample.ok !== "object") problems.push(`other samples[${i}]: not { ok: {...} }`);
  }

  // Off-shape answers (the SDK's own tests of its reading): a known word
  // whose members are wrong stays a refusal or a failure as the host said,
  // with the code `unknown`; only an answer that is none of ok, refused and
  // error is `unreadable`, and always says which answer and what was wrong.
  const expect = (what, error, code, refused) => {
    if (error?.code !== code || error.refused !== refused) problems.push(`off shape, ${what}: read as ${error?.code} (refused ${error?.refused}), not ${code} (refused ${refused})`);
    return error;
  };
  const refusal = (members) => ({ refusal: { reason: "not-https", ...members }, fix: "x" });
  const offRefusal = expect("a refusal with a known reason and a host that is a number", wire.refusedOf(refusal({ host: 1 })), "unknown", true);
  if (offRefusal.detail.word !== "not-https" || offRefusal.detail.raw.host !== 1) problems.push("off shape, a refusal: detail.word and detail.raw are not the word and the host's object");
  expect("a no-grant refusal without its members", wire.refusedOf({ refusal: { reason: "no-grant" }, fix: "x" }), "unknown", true);
  expect("a refusal of a word the SDK does not know", wire.refusedOf({ refusal: { reason: "from-the-future" }, fix: "x" }), "unknown", true);
  const offFailure = expect("a database failure without its code", wire.failedOf({ kind: "database" }), "unknown", false);
  if (offFailure.detail.word !== "database") problems.push("off shape, a failure: detail.word is not the kind");
  expect("a statement failure with a reason the SDK does not know", wire.failedOf({ kind: "statement", reason: "nope" }), "unknown", false);
  for (const [what, answer] of [["a refusal that is not an object", wire.refusedOf.bind(null, { refusal: 3 })], ["a failure that is not an object", wire.failedOf.bind(null, 3)]]) {
    try {
      answer();
      problems.push(`off shape, ${what}: nothing was thrown`);
    } catch (error) {
      if (error?.code !== "unreadable" || typeof error.detail?.what !== "string" || error.detail.what.length < 10) problems.push(`off shape, ${what}: not an unreadable that says what was wrong`);
    }
  }
}

for (const p of problems) console.log(p);
if (problems.length > 0) {
  process.exitCode = 1;
} else {
  console.log(
    `ok    @vm/sdk: src/ compiles with no diagnostic, the committed output is what tsc makes (${emitted.size} files), the casts are the counted ones, modules load, a bundle keeps the errors' names`,
  );
}
