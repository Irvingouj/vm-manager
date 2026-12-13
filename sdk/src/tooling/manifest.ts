// `manifest`: reads a project's manifest.ts without running it or anything
// it imports (blackbox/CONTRACT.md, "The SDK: The Manifest" and "The
// tooling"). The file is parsed with the TypeScript compiler and the one
// `defineManifest(...)` call's argument is read as a plain literal: object
// literals with plain or quoted keys, strings, numbers, booleans, null,
// arrays, and `as const`. Anything else is refused, with where it is.

import { existsSync, readFileSync } from "node:fs";
import path from "node:path";
import ts from "typescript";
import type { DeclaredAccess, ResourceKind } from "../types.js";
import { isList } from "../values.js";
import { AccessLevelWords, accessLevelOf, ResourceKindWords, resourceKindOf } from "../vocabulary.js";

/** The platform's own names, which no Application may take (the API's `reserved-name`). */
const RESERVED = new Set(["api", "auth", "dashboard", "git", "admin", "www"]);

const PLAIN =
  "The Manifest must be a plain literal (objects with plain or quoted keys, strings, numbers, booleans, null, arrays, as const), because the platform reads manifest.ts without running any code: write the value out in place.";

/** A Manifest that cannot be taken: `reason`, a message, and the node it is about (if any). */
class ManifestError extends Error {
  readonly reason: string;
  readonly node: ts.Node | null;

  constructor(reason: string, message: string, node: ts.Node | null = null) {
    super(message);
    this.reason = reason;
    this.node = node;
  }
}

/** What `readManifest` answers when the Manifest is taken: what the command prints. */
export interface TakenManifest {
  readonly name: string;
  readonly description: string;
  readonly declared_access: {
    readonly resources: Readonly<Record<string, { readonly kind: ResourceKind; readonly access: DeclaredAccess }>>;
    readonly secrets?: readonly string[];
    readonly jobs?: readonly string[];
  };
  /** Present only when the Manifest has `static` ("Static files: The Manifest"). */
  readonly static?: { readonly directory: string; readonly not_found: "handler" | "single-page-application" };
}

/** Why the Manifest cannot be taken, and where. */
export interface ManifestProblem {
  readonly reason: string;
  readonly message: string;
  readonly file: string;
  readonly line: number | null;
  readonly column: number | null;
}

export type ManifestRead = { readonly manifest: TakenManifest } | { readonly error: ManifestProblem };

/**
 * Reads `<project>/manifest.ts`. Answers `{ manifest }` (what the command
 * prints) or `{ error }` (`{ reason, message, file, line, column }`).
 */
export function readManifest(project: string): ManifestRead {
  const file = path.join(project, "manifest.ts");
  if (!existsSync(file)) {
    return failure(file, null, new ManifestError("manifest-missing", `There is no manifest.ts in ${project}. ${HOW}`));
  }
  const text = readFileSync(file, "utf8");
  const source = ts.createSourceFile(file, text, ts.ScriptTarget.Latest, true, ts.ScriptKind.TS);
  try {
    return { manifest: manifestOf(source) };
  } catch (error) {
    if (error instanceof ManifestError) return failure(file, source, error);
    throw error;
  }
}

const HOW =
  'manifest.ts must hold exactly one call: export default defineManifest({ name: "...", description: "...", resources: { ... } }).';

function failure(file: string, source: ts.SourceFile | null, error: ManifestError): { error: ManifestProblem } {
  let line: number | null = null;
  let column: number | null = null;
  if (source !== null && error.node !== null) {
    const at = source.getLineAndCharacterOfPosition(error.node.getStart(source));
    line = at.line + 1;
    column = at.character + 1;
  }
  return { error: { reason: error.reason, message: error.message, file, line, column } };
}

function manifestOf(source: ts.SourceFile): TakenManifest {
  const calls: ts.CallExpression[] = [];
  const visit = (node: ts.Node): void => {
    if (ts.isCallExpression(node) && calleeName(node.expression) === "defineManifest") calls.push(node);
    ts.forEachChild(node, visit);
  };
  visit(source);
  const [call, second] = calls;
  if (call === undefined) {
    throw new ManifestError("manifest-missing", `manifest.ts has no defineManifest(...) call. ${HOW}`);
  }
  if (second !== undefined) {
    throw new ManifestError(
      "manifest-missing",
      `manifest.ts has ${calls.length} defineManifest(...) calls; it must have exactly one. ${HOW}`,
      second,
    );
  }
  const [argument] = call.arguments;
  if (call.arguments.length !== 1 || argument === undefined) {
    throw new ManifestError(
      "manifest-invalid",
      `defineManifest takes exactly one argument, the Manifest; it was given ${call.arguments.length}.`,
      call,
    );
  }
  return validate(literal(argument, source, "the Manifest"), argument);
}

function calleeName(expression: ts.Expression): string | null {
  if (ts.isIdentifier(expression)) return expression.text;
  if (ts.isPropertyAccessExpression(expression)) return expression.name.text;
  return null;
}

// ---------------------------------------------------------------- the literal

/** A value read from a plain literal, remembering the node each part was written at. */
class Read {
  readonly value: unknown;
  readonly node: ts.Node;
  /** For an object: Map of key → Read. */
  readonly entries: Map<string, Read> | null;

  constructor(value: unknown, node: ts.Node, entries: Map<string, Read> | null = null) {
    this.value = value;
    this.node = node;
    this.entries = entries;
  }
}

function notLiteral(node: ts.Node, source: ts.SourceFile, what: string, where: string): ManifestError {
  const { line, character } = source.getLineAndCharacterOfPosition(node.getStart(source));
  return new ManifestError(
    "manifest-not-literal",
    `${where} is ${what} (line ${line + 1}, column ${character + 1}: ${snippet(node, source)}). ${PLAIN}`,
    node,
  );
}

function snippet(node: ts.Node, source: ts.SourceFile): string {
  const text = node.getText(source).replace(/\s+/g, " ");
  return text.length > 60 ? `${text.slice(0, 57)}...` : text;
}

function literal(node: ts.Node, source: ts.SourceFile, where: string): Read {
  if (ts.isAsExpression(node)) {
    if (ts.isTypeReferenceNode(node.type) && ts.isIdentifier(node.type.typeName) && node.type.typeName.text === "const") {
      return literal(node.expression, source, where);
    }
    throw notLiteral(node, source, "an `as` with a type other than `as const`", where);
  }
  if (ts.isParenthesizedExpression(node)) return literal(node.expression, source, where);
  if (ts.isStringLiteral(node) || ts.isNoSubstitutionTemplateLiteral(node)) return new Read(node.text, node);
  if (ts.isNumericLiteral(node)) return new Read(Number(node.text), node);
  if (
    ts.isPrefixUnaryExpression(node) &&
    (node.operator === ts.SyntaxKind.MinusToken || node.operator === ts.SyntaxKind.PlusToken) &&
    ts.isNumericLiteral(node.operand)
  ) {
    const n = Number(node.operand.text);
    return new Read(node.operator === ts.SyntaxKind.MinusToken ? -n : n, node);
  }
  switch (node.kind) {
    case ts.SyntaxKind.TrueKeyword:
      return new Read(true, node);
    case ts.SyntaxKind.FalseKeyword:
      return new Read(false, node);
    case ts.SyntaxKind.NullKeyword:
      return new Read(null, node);
    default:
      break;
  }
  if (ts.isArrayLiteralExpression(node)) {
    const items = node.elements.map((element, index) => {
      if (ts.isSpreadElement(element)) throw notLiteral(element, source, "a spread (...)", `${where}[${index}]`);
      if (ts.isOmittedExpression(element)) throw notLiteral(node, source, "an array with a hole", where);
      return literal(element, source, `${where}[${index}]`).value;
    });
    return new Read(items, node);
  }
  if (ts.isObjectLiteralExpression(node)) {
    const entries = new Map();
    const value: Record<string, unknown> = {};
    for (const property of node.properties) {
      if (ts.isSpreadAssignment(property)) throw notLiteral(property, source, "a spread (...)", `in ${where}, an entry`);
      if (ts.isShorthandPropertyAssignment(property)) {
        throw notLiteral(
          property,
          source,
          `a shorthand property (\`${property.name.text}\`, a value read from elsewhere)`,
          `${where}.${property.name.text}`,
        );
      }
      if (!ts.isPropertyAssignment(property)) {
        throw notLiteral(property, source, "a method or accessor", `in ${where}, an entry`);
      }
      const name = property.name;
      let key: string;
      if (ts.isIdentifier(name) || ts.isStringLiteral(name) || ts.isNoSubstitutionTemplateLiteral(name)) {
        key = name.text;
      } else if (ts.isNumericLiteral(name)) {
        key = String(Number(name.text));
      } else if (ts.isComputedPropertyName(name)) {
        throw notLiteral(name, source, "a computed key ([...])", `in ${where}, a key`);
      } else {
        throw notLiteral(name, source, "a key that is not a plain or quoted name", `in ${where}, a key`);
      }
      const inner = `${where === "the Manifest" ? "" : `${where}.`}${key}`;
      if (entries.has(key)) {
        throw new ManifestError("manifest-invalid", `\`${inner}\` is given twice; give each field once.`, name);
      }
      const read = literal(property.initializer, source, `\`${inner}\``);
      entries.set(key, read);
      value[key] = read.value;
    }
    return new Read(value, node, entries);
  }
  throw notLiteral(node, source, describe(node), where);
}

function describe(node: ts.Node): string {
  if (ts.isIdentifier(node)) {
    return node.text === "undefined" ? "`undefined`" : `the name \`${node.text}\` (a value defined or imported elsewhere)`;
  }
  if (ts.isCallExpression(node) || ts.isNewExpression(node)) return "a call";
  if (ts.isTemplateExpression(node)) return "a template with a substitution (${...})";
  if (ts.isPropertyAccessExpression(node) || ts.isElementAccessExpression(node)) return "a value read from another object";
  if (ts.isArrowFunction(node) || ts.isFunctionExpression(node)) return "a function";
  if (ts.isConditionalExpression(node) || ts.isBinaryExpression(node) || ts.isPrefixUnaryExpression(node)) {
    return "a computed expression";
  }
  if (ts.isSatisfiesExpression(node)) return "a `satisfies` expression";
  return `an expression that is not a literal (${ts.SyntaxKind[node.kind]})`;
}

// ---------------------------------------------------------------- the shape

const invalid = (message: string, node: ts.Node | null): ManifestError => new ManifestError("manifest-invalid", message, node);

function validate(read: Read, argument: ts.Node): TakenManifest {
  if (read.entries === null) {
    throw invalid("The Manifest must be an object: { name, description, resources }.", argument);
  }
  const fields = read.entries;
  for (const [key, field] of fields) {
    if (!["name", "description", "resources", "secrets", "jobs", "static"].includes(key)) {
      throw invalid(
        `The Manifest has no field \`${key}\`: it has \`name\`, \`description\`, \`resources\`, \`secrets\`, \`jobs\` and \`static\`.`,
        field.node,
      );
    }
  }
  const name = fields.get("name");
  if (name === undefined) {
    throw invalid('The Manifest has no `name`: give the Application\'s name, as name: "incident-board".', read.node);
  }
  if (typeof name.value !== "string") throw invalid("`name` must be a string: the Application's name.", name.node);
  const checked = checkName(name.value);
  if (checked.verdict !== "valid") throw invalid(`\`name\` ${JSON.stringify(name.value)} ${checked.why}`, name.node);
  const description = fields.get("description");
  if (description === undefined) {
    throw invalid(
      "The Manifest has no `description`: give one sentence saying what the Application does, and for whom.",
      read.node,
    );
  }
  if (typeof description.value !== "string") {
    throw invalid("`description` must be a string: one sentence saying what the Application does.", description.node);
  }
  const resources = fields.get("resources");
  if (resources === undefined) {
    throw invalid(
      'The Manifest has no `resources`: list the shared databases it uses, as resources: { devops: { kind: "postgres", access: "read" } }, or resources: {} for none.',
      read.node,
    );
  }
  if (resources.entries === null) {
    throw invalid(
      '`resources` must be an object: { <Resource name>: { kind: "postgres", access: "read" | "write" } }.',
      resources.node,
    );
  }
  const declared: Record<string, { kind: ResourceKind; access: DeclaredAccess }> = {};
  for (const [resource, declaration] of resources.entries) {
    const where = `\`resources.${resource}\``;
    if (resource.length === 0) throw invalid("A Resource name in `resources` is empty.", declaration.node);
    if (declaration.entries === null) {
      throw invalid(
        `${where} must be { kind: "postgres", access: "read" | "write" } or { kind: "storage", access: "read" | "write" }.`,
        declaration.node,
      );
    }
    for (const [key, field] of declaration.entries) {
      if (key !== "kind" && key !== "access") {
        throw invalid(`${where} has no field \`${key}\`: it has \`kind\` and \`access\`.`, field.node);
      }
    }
    const kind = declaration.entries.get("kind");
    if (kind === undefined) {
      throw invalid(
        `${where} has no \`kind\`: give kind: "postgres" (a shared database) or kind: "storage" (a Storage Resource).`,
        declaration.node,
      );
    }
    const resourceKind = resourceKindOf(kind.value);
    if (resourceKind === undefined) {
      throw invalid(
        `${where}.kind is ${JSON.stringify(kind.value)}: the kinds are "postgres" (a shared database) and "storage" (a Storage Resource).`,
        kind.node,
      );
    }
    const access = declaration.entries.get("access");
    if (access === undefined) {
      throw invalid(`${where} has no \`access\`: give access: "read" or access: "write".`, declaration.node);
    }
    if (access.value === AccessLevelWords.structure && resourceKind === ResourceKindWords.storage) {
      throw invalid(
        `${where}.access is "structure": a Storage Resource has two levels, declare "read" or "write".`,
        access.node,
      );
    }
    if (access.value === AccessLevelWords.structure) {
      throw invalid(
        `${where}.access is "structure", which is not something an Application declares (it is for building only): declare "read" or "write".`,
        access.node,
      );
    }
    const level = accessLevelOf(access.value);
    if (level === undefined || level === AccessLevelWords.structure) {
      throw invalid(`${where}.access is ${JSON.stringify(access.value)}: it must be "read" or "write".`, access.node);
    }
    declared[resource] = { kind: resourceKind, access: level };
  }
  const files = fields.get("static");
  const bindings = fields.get("secrets");
  const jobs = fields.get("jobs");
  const access = {
    resources: declared,
    ...(bindings === undefined ? {} : { secrets: namesOf(bindings, "secrets", "Secret") }),
    ...(jobs === undefined ? {} : { jobs: namesOf(jobs, "jobs", "Job") }),
  };
  const taken = { name: name.value, description: description.value, declared_access: access };
  return files === undefined ? taken : { ...taken, static: staticOf(files) };
}

function namesOf(field: Read, key: string, kind: string): string[] {
  const items = field.value;
  if (!isList(items) || items.length > 32) {
    throw invalid(`\`${key}\` must be a list of at most 32 ${kind} names.`, field.node);
  }
  const names = new Set<string>();
  for (const name of items) {
    if (typeof name !== "string" || !/^[a-z][a-z0-9_]{0,62}$/.test(name) || names.has(name)) {
      throw invalid(`Give each ${kind} name once: 1 to 63 lower-case letters, digits or underscores, starting with a letter.`, field.node);
    }
    names.add(name);
  }
  return [...names];
}

/** The `static` member: `{ directory, notFound? }` (blackbox/CONTRACT.md, "Static files: The Manifest"). */
function staticOf(read: Read): { directory: string; not_found: "handler" | "single-page-application" } {
  if (read.entries === null) {
    throw invalid(
      '`static` must be an object: { directory: "public", notFound: "handler" | "single-page-application" }.',
      read.node,
    );
  }
  for (const [key, field] of read.entries) {
    if (key !== "directory" && key !== "notFound") {
      throw invalid(`\`static\` has no field \`${key}\`: it has \`directory\` and \`notFound\`.`, field.node);
    }
  }
  const directory = read.entries.get("directory");
  if (directory === undefined) {
    throw invalid('`static` has no `directory`: give the folder of the project to serve, as directory: "public".', read.node);
  }
  if (typeof directory.value !== "string") {
    throw invalid("`static.directory` must be a string: the folder of the project to serve.", directory.node);
  }
  const written = directory.value.endsWith("/") ? directory.value.slice(0, -1) : directory.value;
  const fault = directoryFault(written);
  if (fault !== null) {
    throw invalid(`\`static.directory\` ${JSON.stringify(directory.value)} ${fault}`, directory.node);
  }
  let notFound: "handler" | "single-page-application" = "handler";
  const word = read.entries.get("notFound");
  if (word !== undefined) {
    if (word.value !== "handler" && word.value !== "single-page-application") {
      throw invalid(
        `\`static.notFound\` is ${JSON.stringify(word.value)}: it must be "handler" or "single-page-application".`,
        word.node,
      );
    }
    notFound = word.value;
  }
  return { directory: written, not_found: notFound };
}

/** Why `directory` (a trailing `/` dropped) is not a folder inside the project, or null. */
function directoryFault(directory: string): string | null {
  if (directory.length === 0) return "is empty: name a folder inside the project, as \"public\".";
  if (directory.startsWith("/") || directory.includes("\\")) {
    return "must be relative to the project's root, with / between its parts: write it as \"public\".";
  }
  for (const part of directory.split("/")) {
    if (part === "") return "has an empty part (//): write each folder once, with a single /.";
    if (part === "." || part === "..") return "must stay inside the project: it has a . or .. part.";
  }
  return null;
}

/** What the platform's API would say of an Application's name: taken, not a name, or one of its own. */
export type NameVerdict =
  | { readonly verdict: "valid" }
  | { readonly verdict: "invalid"; readonly why: string }
  | { readonly verdict: "reserved"; readonly why: string };

/**
 * Whether the platform's API would take `name` as an Application's name
 * (`registry::check_name`, which decides): the same verdict for the same
 * name, held by `wire-samples.json`'s `names`, which the host's own check
 * makes and `sdk/check.js` reads.
 */
export function checkName(name: string): NameVerdict {
  if (name.length < 1 || name.length > 63) return { verdict: "invalid", why: "must be 1 to 63 characters long." };
  if (!/^[a-z0-9-]+$/.test(name)) {
    return { verdict: "invalid", why: "may hold only lower-case letters, digits and hyphens (a DNS label)." };
  }
  if (name.startsWith("-") || name.endsWith("-")) return { verdict: "invalid", why: "must not start or end with a hyphen." };
  if (name.startsWith("xn--")) return { verdict: "invalid", why: 'must not start with "xn--".' };
  if (RESERVED.has(name)) {
    return { verdict: "reserved", why: `is one of the platform's own names (${[...RESERVED].join(", ")}): choose another.` };
  }
  return { verdict: "valid" };
}
