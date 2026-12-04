// `globals`: the declarations of the globals an Application's code has when
// it runs (blackbox/CONTRACT.md, "A project is type-checked against what the
// platform serves"), and the names they declare.
//
//   node <sdk>/tooling/main.js globals                  the global value names
//                                                       sdk/globals.d.ts
//                                                       declares, a JSON array
//   node <sdk>/tooling/main.js globals --declarations   the text of
//                                                       sdk/globals.d.ts, made
//                                                       again
//
// The declarations are taken, not typed: for each name of
// globals-served.json, the statements TypeScript's own lib.webworker.d.ts
// (and its iterable and async-iterable parts) has of that name, and then,
// over and over, the interfaces and types those name, until nothing new is
// named; nothing else. Before the names are followed, the members the
// running program lacks are left out and the unions over what is not served
// are narrowed (globals-edits.ts). TypeScript's parser reads the library and its
// printer writes what is taken, in the library's order. lib.webworker.d.ts
// is the library a worker has: it has every name served and none of a
// page's (`document`, `window`, `localStorage`, ...), so nothing is cut out
// of what is taken, where lib.dom.d.ts would bring a page's interfaces with
// `EventTarget` and the events. What the library lacks and the platform
// serves is globals-by-hand.d.ts, printed as the second part.
import { existsSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import ts from "typescript";
import { narrowUnions, omitMembers } from "./globals-edits.js";
/** This folder (`tooling/` of the package). */
const HERE = path.dirname(fileURLToPath(import.meta.url));
/** The names served, beside this script. */
const SERVED = path.join(HERE, "globals-served.json");
/** The standard's members the running program lacks, left out, beside this script. */
const OMITTED = path.join(HERE, "globals-members-omitted.json");
/** The unions narrowed to what is served, beside this script. */
const NARROWED = path.join(HERE, "globals-narrowed.json");
/** The declarations written by hand, beside this script. */
const BY_HAND = path.join(HERE, "globals-by-hand.d.ts");
/** The declarations as the package ships them. */
const DECLARED = path.join(HERE, "..", "globals.d.ts");
/** TypeScript's library files the declarations are taken from, in order. */
const LIBRARY = ["lib.webworker.d.ts", "lib.webworker.iterable.d.ts", "lib.webworker.asynciterable.d.ts"];
const HEADER = `// The globals an Application's code has when it runs on the platform
// (blackbox/CONTRACT.md, "A project is type-checked against what the platform
// serves"). A project names this file in its tsconfig.json
// ("types": ["@vm/sdk/globals"]) beside "lib": ["ES2022"]; what is not
// declared here is not served.
//
// Made by \`node sdk/tooling/main.js globals --declarations\`; do not edit.
// The first part is taken from TypeScript ${ts.version}'s ${LIBRARY.join(", ")}:
// the names of sdk/tooling/globals-served.json and every type they need,
// without the members of sdk/tooling/globals-members-omitted.json (the
// running program lacks them) and with the unions of
// sdk/tooling/globals-narrowed.json narrowed to what is served.
// The second part is sdk/tooling/globals-by-hand.d.ts.
`;
/** Of a top-level statement: its name and whether it declares a value. */
function named(statement) {
    if (ts.isInterfaceDeclaration(statement) || ts.isTypeAliasDeclaration(statement)) {
        return { name: statement.name.text, value: false };
    }
    if (ts.isFunctionDeclaration(statement) || ts.isClassDeclaration(statement)) {
        return statement.name === undefined ? null : { name: statement.name.text, value: true };
    }
    if (ts.isModuleDeclaration(statement) && ts.isIdentifier(statement.name)) {
        return { name: statement.name.text, value: true };
    }
    if (ts.isVariableStatement(statement)) {
        const first = statement.declarationList.declarations[0];
        return first !== undefined && ts.isIdentifier(first.name) ? { name: first.name.text, value: true } : null;
    }
    return null;
}
/** The leftmost name of a name that may be qualified (`A.B` is `A`). */
function leftmost(name) {
    if (ts.isIdentifier(name))
        return name.text;
    if (ts.isQualifiedName(name))
        return leftmost(name.left);
    if (ts.isPropertyAccessExpression(name))
        return leftmost(name.expression);
    return null;
}
/** The names `node` refers to: as a type, and as a value (`typeof X`). */
function references(node, types, values) {
    const visit = (child) => {
        if (ts.isTypeReferenceNode(child)) {
            const name = leftmost(child.typeName);
            if (name !== null)
                types.add(name);
        }
        else if (ts.isExpressionWithTypeArguments(child)) {
            const name = leftmost(child.expression);
            if (name !== null)
                types.add(name);
        }
        else if (ts.isTypeQueryNode(child)) {
            const name = leftmost(child.exprName);
            if (name !== null)
                values.add(name);
        }
        ts.forEachChild(child, visit);
    };
    visit(node);
}
/** The names served, as globals-served.json lists them. */
function servedNames() {
    const read = JSON.parse(readFileSync(SERVED, "utf8"));
    if (typeof read !== "object" || read === null || !("served" in read) || !Array.isArray(read.served)) {
        throw new Error(`${SERVED} has no "served" array`);
    }
    const names = [];
    const listed = read.served;
    for (const name of listed) {
        if (typeof name !== "string")
            throw new Error(`${SERVED}: a name served that is not text`);
        names.push(name);
    }
    return names;
}
/** The text of globals.d.ts, made from TypeScript's library and the two files beside this script. */
export function declarations() {
    const folder = path.dirname(ts.getDefaultLibFilePath({}));
    const byName = new Map();
    let order = 0;
    for (const file of LIBRARY) {
        const full = path.join(folder, file);
        if (!existsSync(full))
            throw new Error(`TypeScript ${ts.version} has no ${file}`);
        const source = ts.createSourceFile(full, readFileSync(full, "utf8"), ts.ScriptTarget.ES2022, true);
        for (const statement of source.statements) {
            const name = named(statement);
            if (name === null)
                continue;
            const entry = byName.get(name.name) ?? { types: [], values: [] };
            (name.value ? entry.values : entry.types).push({ statement, source, order });
            byName.set(name.name, entry);
            order += 1;
        }
    }
    // Both edits before the references are followed: a type named only by
    // what is left out is not taken.
    omitMembers(byName, OMITTED);
    narrowUnions(byName, NARROWED);
    const taken = new Map();
    const typesSeen = new Set();
    const valuesSeen = new Set();
    const typesToTake = [];
    const valuesToTake = [];
    for (const name of servedNames()) {
        const entry = byName.get(name);
        if (entry === undefined)
            throw new Error(`${name} is served and TypeScript's ${LIBRARY[0]} does not declare it`);
        valuesToTake.push(name);
        typesToTake.push(name);
    }
    const take = (item) => {
        if (taken.has(item.order))
            return;
        taken.set(item.order, item);
        const types = new Set();
        const values = new Set();
        references(item.statement, types, values);
        typesToTake.push(...types);
        valuesToTake.push(...values);
    };
    while (typesToTake.length > 0 || valuesToTake.length > 0) {
        const type = typesToTake.pop();
        if (type !== undefined && !typesSeen.has(type)) {
            typesSeen.add(type);
            for (const item of byName.get(type)?.types ?? [])
                take(item);
        }
        const value = valuesToTake.pop();
        if (value !== undefined && !valuesSeen.has(value)) {
            valuesSeen.add(value);
            for (const item of byName.get(value)?.values ?? [])
                take(item);
        }
    }
    const printer = ts.createPrinter({ newLine: ts.NewLineKind.LineFeed, removeComments: false });
    const first = [...taken.values()]
        .sort((a, b) => a.order - b.order)
        .map((item) => printer.printNode(ts.EmitHint.Unspecified, item.statement, item.source));
    const handSource = ts.createSourceFile(BY_HAND, readFileSync(BY_HAND, "utf8"), ts.ScriptTarget.ES2022, true);
    const second = handSource.statements.map((statement) => printer.printNode(ts.EmitHint.Unspecified, statement, handSource));
    return [
        HEADER,
        "// The first part: taken from TypeScript's library.\n",
        first.join("\n"),
        "",
        "// The second part: by hand (sdk/tooling/globals-by-hand.d.ts), each with the standard it follows.\n",
        second.join("\n"),
        "",
    ].join("\n");
}
/** The global value names `text` (a declarations file) declares at the top level, sorted, each once. */
export function declaredNames(text) {
    const source = ts.createSourceFile("globals.d.ts", text, ts.ScriptTarget.ES2022, true);
    const names = new Set();
    for (const statement of source.statements) {
        if (ts.isVariableStatement(statement)) {
            for (const declaration of statement.declarationList.declarations) {
                if (ts.isIdentifier(declaration.name))
                    names.add(declaration.name.text);
            }
        }
        else if ((ts.isFunctionDeclaration(statement) || ts.isClassDeclaration(statement)) && statement.name) {
            names.add(statement.name.text);
        }
    }
    return [...names].sort();
}
/** What `globals` prints: the names sdk/globals.d.ts declares, or with `--declarations` the file made again. */
export function globals(args) {
    if (args.length === 1 && args[0] === "--declarations")
        return declarations();
    if (args.length > 0)
        throw new Error("usage: node tooling/main.js globals [--declarations]");
    return `${JSON.stringify(declaredNames(readFileSync(DECLARED, "utf8")))}\n`;
}
