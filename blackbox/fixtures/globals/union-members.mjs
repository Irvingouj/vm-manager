// The members of a union type alias that `sdk/globals.d.ts` declares, read
// with TypeScript's parser (the TypeScript the repository pins), as one JSON
// array of names on standard output, for `blackbox/tests/sdk_globals.rs`.
// A member that is not a plain name of a type (a literal, a generic with
// arguments) is printed as its text.
//
// node blackbox/fixtures/globals/union-members.mjs <alias> [<the declarations>]

import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import ts from "typescript";

const here = path.dirname(fileURLToPath(import.meta.url));
const alias = process.argv[2];
const file = path.resolve(process.argv[3] ?? path.join(here, "..", "..", "..", "sdk", "globals.d.ts"));
if (!alias) {
  process.stderr.write("usage: union-members.mjs <alias> [<file>]\n");
  process.exit(2);
}
const source = ts.createSourceFile(file, fs.readFileSync(file, "utf8"), ts.ScriptTarget.ES2022, true);
const found = [];
const visit = (node) => {
  if (ts.isTypeAliasDeclaration(node) && node.name.text === alias) found.push(node.type);
  ts.forEachChild(node, visit);
};
visit(source);
if (found.length !== 1) {
  process.stderr.write(`expected one type alias ${alias} in ${file}, found ${found.length}\n`);
  process.exit(1);
}
const type = found[0];
const members = ts.isUnionTypeNode(type) ? type.types : [type];
process.stdout.write(JSON.stringify(members.map((m) => m.getText(source))) + "\n");
