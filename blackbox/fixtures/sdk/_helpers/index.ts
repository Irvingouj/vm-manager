// What the SDK fixture projects share (docs/adr/0031): each project imports
// these by a relative path and the tooling's bundle holds them, so that a
// helper is written once and not once for each Application. The raw
// fixtures (`blackbox/fixtures/*.js`) are sent as they are, as one classic
// script each, and cannot import anything: `sdk/check.js` counts the
// helpers they still write for themselves.
import { type ErrorCode, PlatformError } from "@vm/sdk";
import { TransactionRollbackError } from "drizzle-orm";

/** A JSON answer. */
export const json = (value: unknown, status = 200): Response => Response.json(value, { status });

/** Resolves after `ms` milliseconds. */
export const sleep = (ms: number): Promise<void> => new Promise((resolve) => setTimeout(resolve, ms));

/**
 * The one place the SDK fixtures force a value past the types on purpose: a
 * call the compiler refuses (an undeclared Resource, a write through a read
 * declaration, `history` on a handle that has none, a key or options of the
 * wrong shape, a PlatformError constructed by Application code, a body of
 * the wrong kind) and an array column holding nulls that Drizzle types as
 * not null. The black-box tests assert what the SDK and the platform answer
 * to each. `sdk/boundaries.json` counts this cast, and no other in a
 * fixture.
 */
export function forced<T>(value: unknown): T {
  return value as T;
}

/** What a value was inside the Application, as JSON can carry it: a BigInt and a Date do not survive JSON.stringify by themselves. */
export type Described =
  | { type: "null" }
  | { type: "undefined" }
  | { type: "bigint"; text: string }
  | { type: "date"; iso: string }
  | { type: "number"; value: number; text: string }
  | { type: "string"; value: string }
  | { type: "boolean"; value: boolean }
  | { type: "array"; items: Described[] }
  | { type: "object"; entries: { [key: string]: Described } }
  | { type: "other"; text: string };

export function describe(value: unknown): Described {
  if (value === null) return { type: "null" };
  if (value === undefined) return { type: "undefined" };
  if (typeof value === "bigint") return { type: "bigint", text: value.toString() };
  if (value instanceof Date) {
    return { type: "date", iso: Number.isNaN(value.getTime()) ? "Invalid Date" : value.toISOString() };
  }
  if (typeof value === "number") return { type: "number", value, text: String(value) };
  if (typeof value === "string") return { type: "string", value };
  if (typeof value === "boolean") return { type: "boolean", value };
  if (Array.isArray(value)) return { type: "array", items: value.map(describe) };
  if (typeof value === "object") {
    const entries: { [key: string]: Described } = {};
    for (const [key, item] of Object.entries(value)) entries[key] = describe(item);
    return { type: "object", entries };
  }
  return { type: "other", text: String(value) };
}

/** Each row as an object of described columns. */
export function describeRows(rows: readonly object[]): Described[] {
  return rows.map(describe);
}

/** What a caught error was: which classes it is an instance of, and what it carries. */
export interface ErrorDescription {
  readonly isPlatformError: boolean;
  readonly isRefused: boolean;
  readonly isOperationFailed: boolean;
  readonly isRollbackError: boolean;
  readonly isError: boolean;
  readonly isTypeError: boolean;
  readonly name?: string;
  readonly message?: string;
  readonly thrown?: string;
  readonly errorCode?: ErrorCode;
  /** A refusal's detail, as the host said it. */
  readonly refusal?: unknown;
  readonly fix?: string | undefined;
  /** A failure's kind (its code), the SQLSTATE, and the host's object. */
  readonly kind?: ErrorCode;
  readonly code?: string | null;
  readonly detail?: unknown;
}

export function describeError(error: unknown): ErrorDescription {
  const platform = error instanceof PlatformError ? error : null;
  return {
    isPlatformError: platform !== null,
    isRefused: platform?.refused === true,
    isOperationFailed: platform !== null && !platform.refused,
    isRollbackError: error instanceof TransactionRollbackError,
    isError: error instanceof Error,
    isTypeError: error instanceof TypeError,
    ...(error instanceof Error ? { name: error.name, message: error.message } : { thrown: String(error) }),
    ...(platform === null
      ? {}
      : platform.refused
        ? { errorCode: platform.code, refusal: platform.detail, fix: platform.fix }
        : { errorCode: platform.code, kind: platform.code, code: platform.sqlstate ?? null, detail: platform.detail }),
  };
}
