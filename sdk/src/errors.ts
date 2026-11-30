// The two errors an operation rejects with (blackbox/CONTRACT.md, "The SDK:
// Refusals and failures"). Only the SDK makes them: each constructor wants a
// key that never leaves this module, so `new Refused(...)` in Application
// code throws a TypeError. This module is not in the package's exports;
// Application code gets the classes from "@vm/sdk" and the runtime gets the
// makers below.

import { memberOf } from "./values.js";
import type { OperationError, OperationErrorKind, Refusal } from "./types.js";

const MINT = Symbol("made by @vm/sdk");

const freezeCopy = (value: unknown): Record<string, unknown> =>
  value !== null && typeof value === "object" ? Object.freeze({ ...value }) : {};

// Set by the static blocks of the two classes, so that neither has a public
// constructor and the makers below can still make one.
let mintRefused: (refused: unknown) => Refused;
let mintFailed: (error: unknown) => OperationFailed;

/**
 * An operation the platform refused. Escaping `fetch`, it becomes the
 * response 403 with `{ refusal, fix }`. Only the platform makes one.
 */
export class Refused extends Error {
  /** Which condition failed, as the host gave it. */
  declare readonly refusal: Refusal;
  /** One sentence saying what to do. */
  declare readonly fix: string;
  declare readonly name: "Refused";

  static {
    mintRefused = (refused) => new Refused(MINT, memberOf(refused, "refusal"), memberOf(refused, "fix"));
  }

  private constructor(key: symbol, refusal: unknown, fix: unknown) {
    if (key !== MINT) {
      throw new TypeError(
        "Refused is made by the platform only: Application code cannot construct one. Catch it with `error instanceof Refused`.",
      );
    }
    const reason = memberOf(refusal, "reason");
    const sentence = typeof fix === "string" ? fix : "";
    super(`${refusal !== null && typeof refusal === "object" ? String(reason) : "unknown"}: ${sentence}`);
    Object.defineProperties(this, {
      // BOUNDARY (counted in sdk/boundaries.json): the host hands
      // the SDK an untyped object whose shape blackbox/CONTRACT.md fixes, and
      // `structure_facts.rs` holds `Refusal`'s words to the host's.
      refusal: { value: freezeCopy(refusal) as Refusal, enumerable: true },
      fix: { value: sentence, enumerable: true },
    });
  }
}
Object.defineProperty(Refused.prototype, "name", { value: "Refused", writable: true, configurable: true });

/**
 * An operation that failed without being refused: Postgres refused or
 * failed the statement, the statement check refused it, a limit ended it,
 * or the database could not be reached. Escaping `fetch`, it is the
 * platform's fixed 500. Only the platform makes one.
 */
export class OperationFailed extends Error {
  /** The host's `error.kind` (`unknown` when the host's answer had none the SDK could read). */
  declare readonly kind: OperationErrorKind | "unknown";
  /** The SQLSTATE, when `kind` is `database`. */
  declare readonly code: string | undefined;
  /** The host's whole error object. */
  declare readonly detail: OperationError;
  declare readonly name: "OperationFailed";

  static {
    mintFailed = (error) => new OperationFailed(MINT, error);
  }

  private constructor(key: symbol, error: unknown) {
    if (key !== MINT) {
      throw new TypeError(
        "OperationFailed is made by the platform only: Application code cannot construct one. Catch it with `error instanceof OperationFailed`.",
      );
    }
    const detail = freezeCopy(error);
    const kind = typeof detail.kind === "string" ? detail.kind : "unknown";
    const code = kind === "database" && typeof detail.code === "string" ? detail.code : undefined;
    const said = typeof detail.message === "string" ? `: ${detail.message}` : detail.limit ? `: ${detail.limit}` : "";
    super(`${kind}${code ? ` ${code}` : ""}${said}`);
    Object.defineProperties(this, {
      // BOUNDARY (counted in sdk/boundaries.json): the host's
      // words, as above.
      kind: { value: kind as OperationErrorKind | "unknown", enumerable: true },
      code: { value: code, enumerable: true },
      detail: { value: detail as OperationError, enumerable: true },
    });
  }
}
Object.defineProperty(OperationFailed.prototype, "name", {
  value: "OperationFailed",
  writable: true,
  configurable: true,
});

/** The `Refused` of the host's `{ refused: { refusal, fix } }`. */
export function refusedOf(refused: unknown): Refused {
  return mintRefused(refused);
}

/** The `OperationFailed` of the host's `{ error: { kind, ... } }`. */
export function failedOf(error: unknown): OperationFailed {
  return mintFailed(error);
}
