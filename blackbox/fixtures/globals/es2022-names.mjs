// The names of the values ES2022's own library declares at the top level
// (TypeScript's `lib.es2022.d.ts` and what it references), as a JSON array
// on standard output: the standard built-ins of the language, which a
// running Application is held to (CONTRACT.md, "A project is type-checked
// against what the platform serves: The declarations and the running
// program cannot drift apart unseen"). Read by `blackbox/tests/sdk_globals.rs`
// with the TypeScript the repository pins.
//
// node blackbox/fixtures/globals/es2022-names.mjs

import ts from "typescript";

const FILE = "/vm-es2022-names.ts";
const options = {
  target: ts.ScriptTarget.ES2022,
  lib: ["lib.es2022.d.ts"],
  types: [],
  noEmit: true,
};
const host = ts.createCompilerHost(options);
const plainGet = host.getSourceFile.bind(host);
host.getSourceFile = (name, version, ...rest) =>
  name === FILE ? ts.createSourceFile(FILE, "export {};\n", version) : plainGet(name, version, ...rest);
const plainExists = host.fileExists.bind(host);
host.fileExists = (name) => name === FILE || plainExists(name);
const program = ts.createProgram({ rootNames: [FILE], options, host });
const checker = program.getTypeChecker();
const source = program.getSourceFile(FILE);
const names = checker
  .getSymbolsInScope(source, ts.SymbolFlags.Value)
  .filter((s) => (s.declarations ?? []).every((d) => d.getSourceFile().fileName !== FILE))
  .map((s) => ts.symbolName(s))
  .sort();
process.stdout.write(JSON.stringify([...new Set(names)]) + "\n");
