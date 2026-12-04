// The two edits `globals --declarations` makes to what it takes from
// TypeScript's library, both on TypeScript's own tree before the references
// are followed (so that a type named only by what is left out is not taken):
//
//   - globals-members-omitted.json: the standard's members the running
//     program lacks, left out (blackbox/CONTRACT.md, "A project is
//     type-checked against what the platform serves: Members"). A row is
//     `{ of, member, reason }`, `of` the global as code names it (`console`,
//     `crypto.subtle`, `performance`, `Request`, `URL`); the member goes, every
//     overload of it, from the interface that types `of` (for a class: its
//     instances' interface and the constructor's own members, both), and,
//     where it is inherited, the base that brings it goes from the
//     interface's `extends` when every member of that base is a row of the
//     same `of`. A member inherited from a base that keeps others (the
//     language's `Error` under `DOMException`, say) cannot be left out: the
//     declarations do not cut a base, and the row fails the script.
//   - globals-narrowed.json: the unions the standard writes over what the
//     platform does not serve, narrowed. A row is `{ type, members, reason }`:
//     the type alias, and the members of its union left out.
//
// A row that matches nothing, a row given twice, or a narrowing that leaves
// no member, fails the script with the row named.

import { readFileSync } from "node:fs";
import ts from "typescript";

/** A statement of a library file and where it is, as globals.ts takes it. */
export interface Statement {
  statement: ts.Statement;
  readonly source: ts.SourceFile;
  readonly order: number;
}

/** The statements of the library by name: types (interfaces and aliases) and values. */
export type ByName = Map<string, { types: Statement[]; values: Statement[] }>;

/** A row of a list: its members as text, read from JSON. */
type Row = Record<string, unknown>;

/** The rows of the JSON array in `file`, each an object. */
function rowsOf(file: string): Row[] {
  const read: unknown = JSON.parse(readFileSync(file, "utf8"));
  if (!Array.isArray(read)) throw new Error(`${file} is not a JSON array`);
  const listed: unknown[] = read;
  const rows: Row[] = [];
  for (const row of listed) {
    if (typeof row !== "object" || row === null || Array.isArray(row)) throw new Error(`${file}: a row that is not an object`);
    rows.push(Object.fromEntries(Object.entries(row)));
  }
  return rows;
}

/** The text member `name` of `row`, or the script fails naming `file`. */
function text(row: Row, name: string, file: string): string {
  const value = row[name];
  if (typeof value !== "string" || value.trim() === "") throw new Error(`${file}: ${JSON.stringify(row)} has no text "${name}"`);
  return value;
}

/** The name of a member of an interface or a type literal, when it has a plain one. */
function memberName(member: ts.TypeElement): string | null {
  const name = member.name;
  if (name === undefined) return null;
  if (ts.isIdentifier(name) || ts.isStringLiteral(name)) return name.text;
  return null;
}

/** `node` updated, keeping the range of `original` so that its comments are printed. */
function keepingPlace<T extends ts.Node>(node: T, original: ts.Node): T {
  return ts.setTextRange(node, original);
}

/** The interface declarations of `name`. */
function interfaces(byName: ByName, name: string): Statement[] {
  return (byName.get(name)?.types ?? []).filter((s) => ts.isInterfaceDeclaration(s.statement));
}

/** The one variable declaration of the global `name`, and its statement. */
function variable(byName: ByName, name: string): { held: Statement; declaration: ts.VariableDeclaration } | null {
  for (const held of byName.get(name)?.values ?? []) {
    if (!ts.isVariableStatement(held.statement)) continue;
    const declaration = held.statement.declarationList.declarations[0];
    if (declaration !== undefined) return { held, declaration };
  }
  return null;
}

/** The name of the interface a type node names (`Console` of `var console: Console`). */
function referenced(type: ts.TypeNode | undefined): string | null {
  return type !== undefined && ts.isTypeReferenceNode(type) && ts.isIdentifier(type.typeName) ? type.typeName.text : null;
}

/** Where the members of `of` are declared: the interfaces, and the type literal of a class's `var`. */
function targetsOf(byName: ByName, of: string): { interfaces: Statement[]; literal: Statement | null } {
  const [global, ...rest] = of.split(".");
  if (global === undefined) return { interfaces: [], literal: null };
  const found = variable(byName, global);
  if (found === null) return { interfaces: [], literal: null };
  const type = found.declaration.type;
  let name = referenced(type);
  let literal: Statement | null = null;
  if (name === null && type !== undefined && ts.isTypeLiteralNode(type)) {
    name = global;
    literal = found.held;
  }
  for (const part of rest) {
    if (name === null) break;
    let next: string | null = null;
    for (const held of interfaces(byName, name)) {
      if (!ts.isInterfaceDeclaration(held.statement)) continue;
      for (const member of held.statement.members) {
        if (memberName(member) === part && ts.isPropertySignature(member)) next = referenced(member.type);
      }
    }
    name = next;
    literal = null;
  }
  return { interfaces: name === null ? [] : interfaces(byName, name), literal };
}

/** The members of every declaration of the interface `name`. */
function ownMembers(byName: ByName, name: string): Set<string> {
  const names = new Set<string>();
  for (const held of interfaces(byName, name)) {
    if (!ts.isInterfaceDeclaration(held.statement)) continue;
    for (const member of held.statement.members) {
      const named = memberName(member);
      if (named !== null) names.add(named);
    }
  }
  return names;
}

/**
 * The members the interface `name` brings, its own and, through its own
 * `extends`, every base's, over the library's interfaces (each once: a base
 * met twice, or a cycle, is not read again).
 */
function allMembers(byName: ByName, name: string, seen: Set<string> = new Set()): Set<string> {
  const names = ownMembers(byName, name);
  if (seen.has(name)) return names;
  seen.add(name);
  for (const held of interfaces(byName, name)) {
    if (!ts.isInterfaceDeclaration(held.statement)) continue;
    for (const clause of held.statement.heritageClauses ?? []) {
      for (const base of clause.types) {
        if (!ts.isIdentifier(base.expression)) continue;
        for (const m of allMembers(byName, base.expression.text, seen)) names.add(m);
      }
    }
  }
  return names;
}

/** Leaves out the members of `globals-members-omitted.json` (the file `file`). */
export function omitMembers(byName: ByName, file: string): void {
  const byOf = new Map<string, Set<string>>();
  for (const row of rowsOf(file)) {
    const of = text(row, "of", file);
    const member = text(row, "member", file);
    text(row, "reason", file);
    const members = byOf.get(of) ?? new Set<string>();
    if (members.has(member)) throw new Error(`${file}: ${of}.${member} is given twice`);
    members.add(member);
    byOf.set(of, members);
  }
  for (const [of, members] of byOf) {
    const targets = targetsOf(byName, of);
    if (targets.interfaces.length === 0) throw new Error(`${file}: ${of} is not a global the library types with an interface`);
    const matched = new Set<string>();
    for (const held of targets.interfaces) {
      const node = held.statement;
      if (!ts.isInterfaceDeclaration(node)) continue;
      const kept = node.members.filter((member) => {
        const named = memberName(member);
        if (named !== null && members.has(named)) {
          matched.add(named);
          return false;
        }
        return true;
      });
      // A base all of whose members are left out goes from `extends`; one
      // that keeps others stays whole, and what it brings cannot be left out.
      // Its members are counted through its own bases too: a base that
      // extends another whose members are kept is not dropped with them.
      const clauses = (node.heritageClauses ?? []).map((clause) => {
        const types = clause.types.filter((base) => {
          if (!ts.isIdentifier(base.expression)) return true;
          const inherited = allMembers(byName, base.expression.text);
          if (inherited.size === 0 || ![...inherited].every((m) => members.has(m))) return true;
          for (const m of inherited) matched.add(m);
          return false;
        });
        return ts.factory.updateHeritageClause(clause, types);
      });
      const heritage = clauses.filter((clause) => clause.types.length > 0);
      held.statement = keepingPlace(
        ts.factory.updateInterfaceDeclaration(
          node,
          node.modifiers,
          node.name,
          node.typeParameters,
          heritage.length > 0 ? heritage : undefined,
          kept,
        ),
        node,
      );
    }
    const literalHeld = targets.literal;
    if (literalHeld !== null && ts.isVariableStatement(literalHeld.statement)) {
      const statement = literalHeld.statement;
      const declaration = statement.declarationList.declarations[0];
      const type = declaration?.type;
      if (declaration !== undefined && type !== undefined && ts.isTypeLiteralNode(type)) {
        const kept = type.members.filter((member) => {
          const named = memberName(member);
          if (named !== null && members.has(named)) {
            matched.add(named);
            return false;
          }
          return true;
        });
        const updated = ts.factory.updateVariableDeclaration(
          declaration,
          declaration.name,
          declaration.exclamationToken,
          ts.factory.updateTypeLiteralNode(type, ts.factory.createNodeArray(kept)),
          declaration.initializer,
        );
        literalHeld.statement = keepingPlace(
          ts.factory.updateVariableStatement(
            statement,
            statement.modifiers,
            ts.factory.updateVariableDeclarationList(statement.declarationList, [updated]),
          ),
          statement,
        );
      }
    }
    const unmatched = [...members].filter((m) => !matched.has(m));
    if (unmatched.length > 0) {
      throw new Error(
        `${file}: ${unmatched.map((m) => `${of}.${m}`).join(", ")} match no member the declarations write: a member inherited from a base that keeps others (a library interface, or the language's own, such as Error) cannot be left out, the declarations cannot say it`,
      );
    }
  }
}

/** Narrows the unions of `globals-narrowed.json` (the file `file`). */
export function narrowUnions(byName: ByName, file: string): void {
  const seen = new Set<string>();
  for (const row of rowsOf(file)) {
    const type = text(row, "type", file);
    text(row, "reason", file);
    if (seen.has(type)) throw new Error(`${file}: ${type} is given twice`);
    seen.add(type);
    const listed = row["members"];
    if (!Array.isArray(listed) || listed.length === 0) throw new Error(`${file}: ${type} has no "members" to leave out`);
    const out = new Set<string>();
    const names: unknown[] = listed;
    for (const name of names) {
      if (typeof name !== "string") throw new Error(`${file}: ${type} has a member that is not text`);
      out.add(name);
    }
    const held = (byName.get(type)?.types ?? []).find((s) => ts.isTypeAliasDeclaration(s.statement));
    if (held === undefined || !ts.isTypeAliasDeclaration(held.statement) || !ts.isUnionTypeNode(held.statement.type)) {
      throw new Error(`${file}: ${type} is not a union the library declares`);
    }
    const node = held.statement;
    const union = node.type;
    if (!ts.isUnionTypeNode(union)) continue;
    const left = new Set<string>();
    const kept = union.types.filter((member) => {
      const name = referenced(member);
      if (name !== null && out.has(name)) {
        left.add(name);
        return false;
      }
      return true;
    });
    const unmatched = [...out].filter((m) => !left.has(m));
    if (unmatched.length > 0) throw new Error(`${file}: ${unmatched.join(", ")} are not members of the union ${type}`);
    const first = kept[0];
    if (first === undefined) throw new Error(`${file}: narrowing ${type} leaves nothing of it`);
    const narrowed = kept.length === 1 ? first : ts.factory.updateUnionTypeNode(union, ts.factory.createNodeArray(kept));
    held.statement = keepingPlace(
      ts.factory.updateTypeAliasDeclaration(node, node.modifiers, node.name, node.typeParameters, narrowed),
      node,
    );
  }
}
