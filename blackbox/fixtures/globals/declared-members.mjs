// What `sdk/globals.d.ts` declares, read with TypeScript's own checker (the
// TypeScript the repository pins), as one JSON object on standard output,
// for `blackbox/tests/sdk_globals.rs` (CONTRACT.md, "A project is
// type-checked against what the platform serves: Members"):
//
//   { "members": [ { "path", "kind", "members", "optional", "language" } ],
//     "names": [ every name the file declares or refers to as a type ] }
//
// A row of `members` is one object whose members the declaration gives:
//   - kind "namespace": a declared `var` whose type has no constructor and
//     no call (`console`, `crypto`, `performance`), and, one level down, a
//     member of one whose type is such an object (`crypto.subtle`): the
//     object's own members;
//   - kind "static": a class (a `var` with a constructor, or a `class`): the
//     members of the constructor, but `prototype`;
//   - kind "prototype": the members of its instances (the interface's,
//     inherited ones included).
// `optional` lists the members declared with `?`. A function's members
// (`fetch`) are a function's, and are not listed. A member every
// declaration of which is in TypeScript's own library of the language
// (`lib.es*.d.ts`: an `Error`'s `cause`) is not one these declarations give:
// it is not in `members`, and is listed in `language` instead.
//
// node blackbox/fixtures/globals/declared-members.mjs [<the declarations>]

import path from "node:path";
import { fileURLToPath } from "node:url";
import ts from "typescript";

const here = path.dirname(fileURLToPath(import.meta.url));
const file = path.resolve(process.argv[2] ?? path.join(here, "..", "..", "..", "sdk", "globals.d.ts"));
const options = { target: ts.ScriptTarget.ES2022, lib: ["lib.es2022.d.ts"], types: [], noEmit: true };
const program = ts.createProgram({ rootNames: [file], options });
const checker = program.getTypeChecker();
const source = program.getSourceFile(file);
if (!source) {
  process.stderr.write(`cannot read ${file}\n`);
  process.exit(1);
}

const membersOf = (type) => checker.getPropertiesOfType(type);
const isOptional = (symbol) => (symbol.flags & ts.SymbolFlags.Optional) !== 0;
const typeOf = (symbol) => checker.getTypeOfSymbolAtLocation(symbol, source);
const isPlainObject = (type) =>
  (type.flags & ts.TypeFlags.Object) !== 0 &&
  type.getConstructSignatures().length === 0 &&
  type.getCallSignatures().length === 0 &&
  membersOf(type).length > 0;

const rows = [];
const fromTheLanguage = (symbol) => {
  const declarations = symbol.declarations ?? [];
  return (
    declarations.length > 0 &&
    declarations.every((d) => program.isSourceFileDefaultLibrary(d.getSourceFile()))
  );
};
// The members of the language's own types an instance type is built on in
// these declarations: an interface of `lib.es*.d.ts` that a heritage clause
// of its declarations in this file names (`interface DOMException extends
// Error`), or names inside `Omit<..>` or `Pick<..>` (`extends Omit<Error,
// "cause">`): the language's members, even those the clause cuts away.
const languageBases = (type) => {
  const names = [];
  const add = (node) => {
    const found = checker.getSymbolAtLocation(node);
    if (found && (found.flags & ts.SymbolFlags.Interface) !== 0 && fromTheLanguage(found)) {
      for (const p of membersOf(checker.getDeclaredTypeOfSymbol(found))) names.push(p.name);
    }
  };
  for (const d of type.getSymbol()?.declarations ?? []) {
    if (d.getSourceFile() !== source || !ts.isInterfaceDeclaration(d)) continue;
    for (const clause of d.heritageClauses ?? []) {
      for (const t of clause.types) {
        add(t.expression);
        const cut = t.expression.getText(source);
        const first = t.typeArguments?.[0];
        if ((cut === "Omit" || cut === "Pick") && first && ts.isTypeReferenceNode(first)) add(first.typeName);
      }
    }
  }
  return names;
};
const row = (pathName, kind, all, more = []) => {
  const named = all.filter((s) => !s.name.startsWith("__@"));
  const symbols = named.filter((s) => !fromTheLanguage(s));
  const members = symbols.map((s) => s.name).sort();
  const optional = symbols.filter(isOptional).map((s) => s.name).sort();
  const language = [...new Set([...named.filter(fromTheLanguage).map((s) => s.name), ...more])].sort();
  rows.push({ path: pathName, kind, members, optional, language });
};

const globals = new Map();
for (const statement of source.statements) {
  if (ts.isVariableStatement(statement)) {
    for (const d of statement.declarationList.declarations) {
      if (ts.isIdentifier(d.name)) globals.set(d.name.text, d.name);
    }
  } else if (ts.isClassDeclaration(statement) && statement.name) {
    globals.set(statement.name.text, statement.name);
  }
}

for (const [name, node] of [...globals].sort(([a], [b]) => (a < b ? -1 : 1))) {
  const symbol = checker.getSymbolAtLocation(node);
  if (!symbol) continue;
  const type = typeOf(symbol);
  const constructs = type.getConstructSignatures();
  if (constructs.length > 0) {
    row(name, "static", membersOf(type).filter((s) => s.name !== "prototype"));
    const prototype = type.getProperty("prototype");
    const instance = prototype ? typeOf(prototype) : constructs[0].getReturnType();
    row(name, "prototype", membersOf(instance), languageBases(instance));
  } else if (isPlainObject(type)) {
    const members = membersOf(type);
    row(name, "namespace", members);
    for (const member of members) {
      const inner = checker.getNonNullableType(typeOf(member));
      if (isPlainObject(inner)) row(`${name}.${member.name}`, "namespace", membersOf(inner));
    }
  }
}

const names = new Set();
const visit = (node) => {
  if (
    (ts.isInterfaceDeclaration(node) ||
      ts.isTypeAliasDeclaration(node) ||
      ts.isClassDeclaration(node) ||
      ts.isEnumDeclaration(node) ||
      ts.isModuleDeclaration(node) ||
      ts.isFunctionDeclaration(node)) &&
    node.name
  ) {
    names.add(node.name.text);
  }
  if (ts.isVariableDeclaration(node) && ts.isIdentifier(node.name)) names.add(node.name.text);
  if (ts.isTypeReferenceNode(node)) names.add(node.typeName.getText(source));
  if (ts.isExpressionWithTypeArguments(node)) names.add(node.expression.getText(source));
  if (ts.isTypeQueryNode(node)) names.add(node.exprName.getText(source));
  ts.forEachChild(node, visit);
};
visit(source);

process.stdout.write(JSON.stringify({ members: rows, names: [...names].sort() }) + "\n");
