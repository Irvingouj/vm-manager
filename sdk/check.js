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
//      `{}` type, a compiler directive that silences an error. The template
//      and the fixture projects hold none of the casts and directives; the
//      calls a fixture makes past the types on purpose are JavaScript, the
//      files `boundaries.json` counts in `hostile`, and no other.
//   4. The declarations compile with nothing skipped (the projects that use
//      them skip library checks), and the modules load.
//   5. A bundle made by the tooling, evaluated, has the errors by their
//      names: esbuild must not rename the classes.
//
//   6. What the host's own writers make (wire-samples.json) is read by wire.js.
//   7. The Application name rule of the Manifest check gives the verdict the
//      host's own check gave to each name of `names` (wire-samples.json).
//   8. What the SDK sends (operation and member names) is what the host's
//      readers took in `requests` (wire-samples.json), both ways.
//   9. Every tsconfig of the SDK, the template and the fixture projects has
//      the strictness flags (STRICT_FLAGS); the fixture projects use the
//      helpers of blackbox/fixtures/sdk/_helpers and write none of their own;
//      the raw fixtures' own copies of a helper are counted.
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
// globals.d.ts is made by the tooling (`globals --declarations`, held by
// blackbox/tests/structure_facts.rs), globals-by-hand.d.ts is its hand part.
const OWN = new Set(["check.js", "build.js", "check-own-structure.d.ts", "globals.d.ts"]);
const OWN_TOOLING = new Set(["globals-by-hand.d.ts"]);
for (const folder of [here, path.join(here, "tooling")]) {
  if (!fs.existsSync(folder)) continue;
  for (const name of fs.readdirSync(folder)) {
    const file = path.join(folder, name);
    if (!/\.(js|d\.ts)$/.test(name) || !fs.statSync(file).isFile()) continue;
    const own = folder === here ? OWN.has(name) : OWN_TOOLING.has(name);
    if (!emitted.has(file) && !own) {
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
// own tests), and there is none. A call a fixture makes past the types on
// purpose is JavaScript, as a hostile author without the types writes it:
// the files of `hostile` in boundaries.json, each with its reason, and no
// other JavaScript in the template or a fixture project.
const root = path.resolve(here, "..");
function filesUnder(folder, pattern) {
  const found = [];
  if (!fs.existsSync(folder)) return found;
  for (const entry of fs.readdirSync(folder, { withFileTypes: true })) {
    const full = path.join(folder, entry.name);
    if (entry.isDirectory()) {
      if (entry.name !== "node_modules" && !entry.name.startsWith(".")) found.push(...filesUnder(full, pattern));
    } else if (pattern.test(entry.name)) {
      found.push(full);
    }
  }
  return found;
}
const tsFilesUnder = (folder) => filesUnder(folder, /\.(?:ts|mts|cts|tsx)$/);
const jsFilesUnder = (folder) => filesUnder(folder, /\.(?:js|mjs|cjs|jsx)$/);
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
for (const [name, kinds] of Object.entries(projectCounts)) {
  for (const [kind, have] of Object.entries(kinds)) {
    problems.push(
      `${name}: ${have} \`${kind}\`: the template and the fixture projects cast nothing; a call made past the types on purpose is JavaScript, in a file of \`hostile\` (boundaries.json)`,
    );
  }
}
if (table.projects !== undefined) problems.push("boundaries.json: `projects` is gone: the template and the fixture projects cast nothing");

// The JavaScript of the template and the fixture projects: the hostile
// files `hostile` names, each with its reason, and no other; and no
// declaration file, which would type a module by hand.
{
  const hostile = table.hostile.files;
  const found = new Set(
    [...jsFilesUnder(path.join(root, "crates", "vibe", "template")), ...jsFilesUnder(path.join(root, "blackbox", "fixtures", "sdk"))].map((file) =>
      path.relative(root, file),
    ),
  );
  for (const name of found) {
    if (hostile[name] === undefined) {
      problems.push(
        `${name}: JavaScript in the template or a fixture project that boundaries.json does not count in \`hostile\`: write it in TypeScript, or, if it is a hostile call made past the types on purpose, count it with its reason`,
      );
    }
  }
  for (const [name, why] of Object.entries(hostile)) {
    if (!found.has(name)) problems.push(`boundaries.json counts ${name} in \`hostile\`, and there is no such file: remove it from the table`);
    if (typeof why !== "string" || why.length === 0) problems.push(`boundaries.json: ${name} in \`hostile\` gives no reason`);
    if (path.basename(name) !== "hostile.js") problems.push(`boundaries.json: ${name} in \`hostile\` is not named hostile.js: a hostile file is named for what it is`);
  }
  for (const file of [...tsFilesUnder(path.join(root, "crates", "vibe", "template")), ...tsFilesUnder(path.join(root, "blackbox", "fixtures", "sdk"))]) {
    if (file.endsWith(".d.ts")) problems.push(`${path.relative(root, file)}: a declaration file in the template or a fixture project types a module by hand: remove it`);
  }
}

// 4. The declarations compile with nothing skipped, against what a project
// has (ES2022 and the globals the platform serves, globals.d.ts: no
// browser), and the modules load. globals.d.ts also compiles alone.
const alone = ts.createProgram([path.join(here, "globals.d.ts")], {
  strict: true,
  noEmit: true,
  skipLibCheck: false,
  exactOptionalPropertyTypes: true,
  target: ts.ScriptTarget.ES2022,
  lib: ["lib.es2022.d.ts"],
  types: [],
});
for (const d of ts.getPreEmitDiagnostics(alone)) problems.push(`globals.d.ts alone: ${say(d)}`);
const declared = ts.createProgram([path.join(here, "globals.d.ts"), path.join(here, "index.d.ts"), path.join(here, "runtime.d.ts")], {
  strict: true,
  noEmit: true,
  skipLibCheck: false,
  target: ts.ScriptTarget.ES2022,
  module: ts.ModuleKind.ESNext,
  moduleResolution: ts.ModuleResolutionKind.Bundler,
  lib: ["lib.es2022.d.ts"],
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

// 4b. Leaving out members (tooling/globals-edits.js), on a small library of
// its own: a base of `extends` goes only when every member it brings,
// through its own bases too, is left out. `Shown` extends `Middle`, which
// extends `Root`; leaving out `middle` alone keeps `Middle` (its base
// `Root` brings `root`, which is kept), so `middle` cannot be left out and
// the script refuses; leaving out `middle` and `root` drops `Middle`.
// Counting a base's direct members only dropped `Middle` in the first case
// and took `root` with it, without a word.
{
  const { omitMembers } = await import("./tooling/globals-edits.js");
  const library = [
    "interface Root { root(): void }",
    "interface Middle extends Root { middle(): void }",
    "interface Shown extends Middle { own(): void }",
    "declare var shown: Shown;",
  ].join("\n");
  const kept = (omitted) => {
    const source = ts.createSourceFile("lib.check.d.ts", library, ts.ScriptTarget.ES2022, true);
    const byName = new Map();
    source.statements.forEach((statement, order) => {
      const named = ts.isVariableStatement(statement) ? statement.declarationList.declarations[0]?.name : statement.name;
      if (named === undefined || !ts.isIdentifier(named)) return;
      const entry = byName.get(named.text) ?? { types: [], values: [] };
      (ts.isVariableStatement(statement) ? entry.values : entry.types).push({ statement, source, order });
      byName.set(named.text, entry);
    });
    const file = path.join(os.tmpdir(), `vm-check-omitted-${process.pid}.json`);
    fs.writeFileSync(file, JSON.stringify(omitted.map((member) => ({ of: "shown", member, reason: "a check" }))));
    try {
      omitMembers(byName, file);
    } catch {
      return "refused";
    } finally {
      fs.rmSync(file, { force: true });
    }
    const shown = byName.get("Shown").types[0].statement;
    return (shown.heritageClauses ?? []).flatMap((clause) => clause.types.map((base) => base.expression.getText(source)));
  };
  const one = kept(["middle"]);
  if (one !== "refused") problems.push(`globals-edits, a base whose own base keeps members: leaving out middle alone is not refused (Shown extends [${one}])`);
  const both = kept(["middle", "root"]);
  if (both.length !== 0) problems.push(`globals-edits, a base all of whose members (its base's too) are left out: Shown extends [${both}], not nothing`);
}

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

// 5b. The load of a bundle (blackbox/CONTRACT.md, "A Version is made only of
// a bundle that loads: The SDK"): `serve` registers no handler for what
// `defineApp` did not give, the bundle with its source map is the same text
// as without, and `positions` maps the bundle's places to the project's.
{
  const { serve } = await import("./runtime.js");
  const { defineApp, defineManifest } = await import("./index.js");
  for (const [what, value] of [["a number", 42], ["a plain object", { fetch() {} }], ["a function", () => {}], ["null", null]]) {
    if (serve(value) !== undefined) problems.push(`serve: ${what} as the default export registers a handler`);
  }
  if (typeof serve(defineApp(defineManifest({ resources: {} }), { fetch: () => new Response("x") }))?.fetch !== "function") {
    problems.push("serve: what defineApp gives registers no handler");
  }
  const { mapPositions } = await import("./tooling/positions.js");
  const mapped = fs.mkdtempSync(path.join(here, ".check-map-"));
  try {
    fs.mkdirSync(path.join(mapped, "src", "lib"), { recursive: true });
    fs.writeFileSync(path.join(mapped, "src", "lib", "boom.ts"), 'export function boom(): void {\n  throw new Error("BOOM");\n}\n');
    fs.writeFileSync(
      path.join(mapped, "src", "index.ts"),
      'import { defineApp, defineManifest } from "@vm/sdk";\nimport { boom } from "./lib/boom.ts";\nboom();\nexport default defineApp(defineManifest({ resources: {} }), { fetch: () => new Response("x") });\n',
    );
    const mapFile = path.join(os.tmpdir(), `vm-check-map-${process.pid}.json`);
    try {
      const plain = await bundleProject(mapped);
      const withMap = await bundleProject(mapped, { map: mapFile });
      if ("error" in plain || "error" in withMap) {
        problems.push("bundle --map: the check's own project does not build");
      } else {
        if (plain.bundle !== withMap.bundle) problems.push("bundle --map: the bundle is not the same text as without the map");
        const lines = withMap.bundle.split("\n");
        const line = lines.findIndex((text) => text.includes('throw new Error("BOOM")')) + 1;
        const column = (lines[line - 1] ?? "").indexOf("new Error") + 1;
        const found = mapPositions(fs.readFileSync(mapFile, "utf8"), {
          line,
          column,
          error: `Error: BOOM\n    at boom (<anonymous>:${line}:${column})\n    at <anonymous>:1:1`,
        });
        if (found.file !== "src/lib/boom.ts" || found.line !== 2 || found.column !== 9) {
          problems.push(`positions: the throw is at ${found.file}:${found.line}:${found.column}, not src/lib/boom.ts:2:9`);
        }
        if (!found.error?.includes("at boom (src/lib/boom.ts:2:9)")) {
          problems.push(`positions: the stack does not name the project's file: ${found.error}`);
        }
        // The first line is the error's own message, kept as it is even when
        // it looks like a frame; only the stack's frames are rewritten.
        const message = `Error: see <anonymous>:${line}:${column}`;
        const kept = mapPositions(fs.readFileSync(mapFile, "utf8"), {
          line,
          column,
          error: `${message}\n    at boom (<anonymous>:${line}:${column})`,
        });
        if (kept.error?.split("\n")[0] !== message) {
          problems.push(`positions: the error's first line is rewritten: ${kept.error}`);
        }
        if (!kept.error?.includes("at boom (src/lib/boom.ts:2:9)")) {
          problems.push(`positions: a frame after a first line that names a place is not rewritten: ${kept.error}`);
        }
        // A place with no mapping on its own line of the bundle (past the
        // last line) is not mapped, never to a place before it.
        const past = mapPositions(fs.readFileSync(mapFile, "utf8"), { line: lines.length + 5, column: 1, error: null });
        if (past.file !== null || past.line !== null || past.column !== null) {
          problems.push(`positions: a place past the bundle's mappings is mapped to ${past.file}:${past.line}:${past.column}`);
        }
      }
    } finally {
      fs.rmSync(mapFile, { force: true });
    }
  } finally {
    fs.rmSync(mapped, { recursive: true, force: true });
  }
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
  for (const [i, sample] of samples.unserved.entries()) {
    // `storage.get` whose condition did not hold: the metadata and `not_served`, no body.
    const unserved = attempt(`unserved[${i}]`, () => wire.unservedOf(sample));
    if (unserved === undefined || sample.body !== undefined || sample.range !== undefined) problems.push(`unserved[${i}]: not an answer with a not_served and no body or range`);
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
    const id = attempt(`begins[${i}]`, () => wire.beginOf(sample.ok));
    if (id !== undefined && id.length === 0) problems.push(`begins[${i}]: the tx is empty`);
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
  const noGrant = (held, through) => wire.refusedOf({ refusal: { reason: "no-grant", resource: "devops", user: "u-1", needed: "read", held, through, contact: "" }, fix: "x" });
  expect("a no-grant refusal that holds nothing through someone", noGrant(null, { user: "u-1" }), "unknown", true);
  expect("a no-grant refusal that holds a level through nobody", noGrant("structure", null), "unknown", true);
  const heldThrough = noGrant("structure", { everyone: true });
  if (heldThrough?.code !== "no-grant" || heldThrough.detail?.held !== "structure") problems.push(`a no-grant refusal held through everyone: read as ${heldThrough?.code}`);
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


// 7. The name rule of the Manifest check is the host's: `names` holds the
// verdict of `registry::check_name` for a corpus of names (boundaries of the
// length, characters, hyphens, `xn--`, each reserved name).
{
  const { checkName } = await import("./tooling/manifest.js");
  const samples = JSON.parse(fs.readFileSync(path.join(here, "wire-samples.json"), "utf8"));
  if (samples.names.length < 40) problems.push("wire-samples.json has too few names: the corpus is not read");
  for (const { name, verdict } of samples.names) {
    const said = checkName(name).verdict;
    if (said !== verdict) problems.push(`the name ${JSON.stringify(name)}: the host says ${verdict}, tooling/manifest.js checkName says ${said}`);
  }
}

// 8. What the SDK sends. An Application built with the SDK runs against a
// stand-in host that records each call and answers with the host's own
// samples; every call's operation and member names are one of the host's
// `requests`, which the host's readers took (and refuse any other member),
// and every sample is made by some call.
{
  const samples = JSON.parse(fs.readFileSync(path.join(here, "wire-samples.json"), "utf8"));
  const shape = (operation, args) => `${operation} ${Object.keys(args).sort().join(",")}`;
  const wanted = new Set(samples.requests.map((r) => shape(r.operation, r.args)));
  const project = fs.mkdtempSync(path.join(here, ".check-requests-"));
  try {
    fs.mkdirSync(path.join(project, "src", "db"), { recursive: true });
    fs.writeFileSync(
      path.join(project, "src", "db", "schema.ts"),
      `import { integer, pgTable, text } from "drizzle-orm/pg-core";
export const tasks = pgTable("tasks", { id: integer("id").primaryKey(), title: text("title") });
`,
    );
    fs.writeFileSync(
      path.join(project, "src", "index.ts"),
      `import { defineApp, defineManifest } from "@vm/sdk";
import { tasks } from "./db/schema.ts";
const manifest = defineManifest({
  name: "requests",
  description: "calls everything the SDK can ask the host",
  jobs: ["digest"],
  resources: { devops: { kind: "postgres", access: "write" }, marketing: { kind: "storage", access: "write" } },
});
const problems: string[] = [];
async function attempt(what: string, run: () => Promise<unknown>) {
  try { await run(); } catch (e) { problems.push(what + ": " + String(e)); }
}
export default defineApp(manifest, {
  async fetch(_request, ctx) {
    const own = ctx.app().ownDb();
    const shared = ctx.user().db("devops");
    await attempt("select", async () => shared.select().from(tasks));
    await attempt("insert", async () => own.insert(tasks).values({ id: 1, title: "a" }));
    await attempt("sql in a transaction", async () => own.transaction(async (tx) => { await tx.select().from(tasks); }));
    await attempt("transaction on a shared database", async () => shared.transaction(async (tx) => { await tx.select().from(tasks); }));
    try { await own.transaction(async () => { throw new Error("rolled back"); }); } catch (e) { if (!(e instanceof Error) || e.message !== "rolled back") problems.push("rollback: " + String(e)); }
    await attempt("isolation", async () => shared.transaction(async (tx) => { await tx.select().from(tasks); }, { isolationLevel: "serializable" }));
    await attempt("history", async () => ctx.user().ownDb().history(tasks));
    await attempt("history key", async () => ctx.user().ownDb().history(tasks, { id: 1 }));
    await attempt("history before", async () => ctx.user().ownDb().history(tasks, undefined, { before: "5" }));
    await attempt("history key and before", async () => ctx.user().ownDb().history(tasks, { id: 1 }, { before: "5" }));
    await attempt("enqueue", async () => {
      const id = await ctx.user().enqueue("digest", { team: "ops" });
      if (id !== "job-1") problems.push("enqueue did not return the job id");
    });
    const files = ctx.user().storage("marketing");
    await attempt("head", async () => files.head("a"));
    await attempt("get", async () => files.get("a"));
    await attempt("get with a range", async () => files.get("a", { range: { offset: 100, length: 50 } }));
    await attempt("get with a suffix", async () => files.get("a", { range: { suffix: 500 } }));
    await attempt("get with a range header", async () => files.get("a", { range: new Headers({ range: "bytes=100-149" }) }));
    await attempt("get on a condition", async () => files.get("a", { onlyIf: { etagMatches: "e", uploadedBefore: new Date(0) } }));
    await attempt("get on the conditions of a request", async () => files.get("a", { onlyIf: new Headers({ "if-match": "*" }) }));
    await attempt("get by range and on a condition", async () => files.get("a", { range: new Headers({ range: "bytes=0-9" }), onlyIf: new Headers({ "if-range": "x" }) }));
    await attempt("delete", async () => files.delete("a"));
    await attempt("put", async () => files.put("a", "text"));
    await attempt("put with a content type", async () => files.put("a", "text", { contentType: "text/plain" }));
    await attempt("list", async () => files.list());
    await attempt("list with options", async () => files.list({ prefix: "r/", delimiter: "/", limit: 10, cursor: "c" }));
    return Response.json({ problems });
  },
});
`,
    );
    fs.writeFileSync(
      path.join(project, "manifest.ts"),
      `import { defineManifest } from "@vm/sdk";
export default defineManifest({ name: "requests", description: "x", resources: {} });
`,
    );
    const built = await bundleProject(project);
    if ("error" in built) {
      problems.push(`requests: the check's own project does not build: ${built.error.message}`);
    } else {
      const sent = [];
      const answer = (operation) => {
        switch (operation) {
          case "sql": return { ok: samples.tables[0].ok };
          case "tx.begin": return samples.begins[0];
          case "tx.commit":
          case "tx.rollback": return samples.deletes[0];
          case "history": return samples.histories[0];
          case "enqueue": return { ok: "job-1" };
          case "storage.head": return { ok: samples.heads.find((h) => h.ok !== null).ok };
          case "storage.get": return { ok: { ...samples.files[0], body: new ReadableStream() } };
          case "storage.put": return { ok: samples.infos[0] };
          case "storage.delete": return samples.deletes[0];
          case "storage.list": return samples.lists[0];
          default: return { refused: { reason: "unknown-operation" }, fix: "x" };
        }
      };
      const sandbox = {
        Response, Request, URL, TextDecoder, TextEncoder, ReadableStream, Blob, Headers, console,
        env: { VM: { invoke: async (operation, args) => { sent.push({ operation, args }); return answer(operation); } } },
      };
      sandbox.globalThis = sandbox;
      vm.runInNewContext(built.bundle, sandbox);
      const reply = await sandbox.default.fetch(new Request("http://example.invalid/"), { user: () => ({ id: "u", groups: [] }) });
      const said = await reply.json();
      for (const problem of said.problems) problems.push(`requests: a call of the check's Application failed: ${problem}`);
      const made = new Set(sent.map((call) => shape(call.operation, call.args)));
      const enqueue = sent.find((call) => call.operation === "enqueue");
      const expected = samples.requests.find((call) => call.operation === "enqueue");
      if (!enqueue || !expected || enqueue.args.name !== expected.args.name || enqueue.args.payload_json !== expected.args.payload_json) {
        problems.push("requests: enqueue must send the declared name and the JSON payload as text");
      }
      for (const call of made) {
        if (!wanted.has(call)) problems.push(`requests: the SDK sends \`${call}\`, which the host's readers did not take (wire-samples.json, requests): the host's argument names and the SDK's differ`);
      }
      for (const call of wanted) {
        if (!made.has(call)) problems.push(`requests: the host takes \`${call}\` and no call of the SDK makes it: add the call to this check, or remove the sample`);
      }
    }
  } finally {
    fs.rmSync(project, { recursive: true, force: true });
  }
}

// 9. Strictness, and the fixtures' helpers.
const STRICT_FLAGS = [
  "strict",
  "noUncheckedIndexedAccess",
  "exactOptionalPropertyTypes",
  "noImplicitOverride",
  "noFallthroughCasesInSwitch",
  "noPropertyAccessFromIndexSignature",
  "useUnknownInCatchVariables",
];
{
  const configs = [
    path.join(here, "tsconfig.json"),
    path.join(here, "tsconfig.tooling.json"),
    ...tsconfigsUnder(path.join(root, "crates", "vibe", "template")),
    ...tsconfigsUnder(path.join(root, "blackbox", "fixtures")),
    ...tsconfigsUnder(path.join(root, "blackbox", "sdk-types", "projects")),
  ];
  for (const file of configs) {
    const read = ts.readConfigFile(file, ts.sys.readFile);
    const parsed = ts.parseJsonConfigFileContent(read.config, ts.sys, path.dirname(file));
    for (const flag of STRICT_FLAGS) {
      if (parsed.options[flag] !== true) problems.push(`${path.relative(root, file)}: \`${flag}\` is not on`);
    }
  }
  if (configs.length < 12) problems.push(`strictness: only ${configs.length} tsconfig.json found: the folders were not read`);

  // A fixture project writes none of the helpers `_helpers` has.
  const HELPERS = /(?:^|\n)\s*(?:export\s+)?(?:async\s+)?(?:const|function)\s+(json|sleep|forced|describe|describeRows|describeError)\b/;
  const fixtureSdk = path.join(root, "blackbox", "fixtures", "sdk");
  for (const file of [...tsFilesUnder(fixtureSdk), ...jsFilesUnder(fixtureSdk)]) {
    const name = path.relative(root, file);
    if (name.includes(`${path.sep}_helpers${path.sep}`)) continue;
    const found = HELPERS.exec(fs.readFileSync(file, "utf8"));
    if (found !== null) problems.push(`${name}: writes its own \`${found[1]}\`: import it from blackbox/fixtures/sdk/_helpers`);
  }
  // The raw fixtures are sent as they are, each one classic script: they
  // cannot import. Their own copies of a helper are counted, and only shrink.
  const raw = {};
  for (const name of fs.readdirSync(path.join(root, "blackbox", "fixtures"))) {
    if (!name.endsWith(".js")) continue;
    const text = fs.readFileSync(path.join(root, "blackbox", "fixtures", name), "utf8");
    for (const helper of ["json", "message", "sleep"]) {
      if (new RegExp(`^\\s*const ${helper} = `, "m").test(text)) raw[helper] = (raw[helper] ?? 0) + 1;
    }
  }
  const allowedRaw = table.rawFixtures.helpers;
  for (const helper of new Set([...Object.keys(raw), ...Object.keys(allowedRaw)])) {
    const have = raw[helper] ?? 0;
    const most = allowedRaw[helper] ?? 0;
    if (have > most) problems.push(`blackbox/fixtures/*.js: ${have} copies of \`${helper}\`, boundaries.json allows ${most}: a raw fixture cannot import, but no new copy is added`);
    if (have < most) problems.push(`blackbox/fixtures/*.js: ${have} copies of \`${helper}\`, boundaries.json counts ${most}: lower the count`);
  }
}
function tsconfigsUnder(folder) {
  const found = [];
  if (!fs.existsSync(folder)) return found;
  for (const entry of fs.readdirSync(folder, { withFileTypes: true })) {
    const full = path.join(folder, entry.name);
    if (entry.isDirectory()) {
      if (entry.name !== "node_modules" && !entry.name.startsWith(".")) found.push(...tsconfigsUnder(full));
    } else if (entry.name === "tsconfig.json") {
      found.push(full);
    }
  }
  return found;
}

for (const p of problems) console.log(p);
if (problems.length > 0) {
  process.exitCode = 1;
} else {
  console.log(
    `ok    @vm/sdk: src/ compiles with no diagnostic, the committed output is what tsc makes (${emitted.size} files), the casts are the counted ones (none in the template and the fixtures, whose hostile calls are the ${Object.keys(table.hostile.files).length} counted JavaScript files), modules load, a bundle keeps the errors' names, the Manifest's name rule and the SDK's calls are the host's, every tsconfig is strict`,
  );
}
