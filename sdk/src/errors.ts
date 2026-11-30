// The one error an operation rejects with (blackbox/CONTRACT.md, "The SDK:
// Refusals and failures"): `PlatformError`, whose `code` is the host's
// refusal reason or failure kind, or one of the SDK's own, and whose
// `detail` is what the host said of that code, typed for it. Only the SDK
// makes one: the constructor wants a key that never leaves this module's
// reach, so `new PlatformError(...)` in Application code does not compile
// and throws a TypeError. This module is not in the package's exports;
// Application code gets the class from "@vm/sdk" and the runtime gets the
// key and the makers (wire.ts) from here.

import type { ErrorCode, ErrorDetails } from "./types.js";

/** The key a `PlatformError` is made with. Not reachable from Application code. */
export const MINT = Symbol("made by @vm/sdk");

/**
 * What an operation rejects with: the host refused it, or it failed, or the
 * SDK could not read the host's answer. Escaping `fetch`, a refusal becomes
 * the response 403 with `{ refusal, fix }`; any other is an uncaught error
 * (the platform's fixed 500). Only the platform makes one.
 */
export class PlatformError<C extends ErrorCode = ErrorCode> extends Error {
  /** The host's refusal reason or failure kind, or `unreadable` or `unknown`: the SDK's own. */
  declare readonly code: C;
  /** What the host said of that code (the host's object, typed for it). */
  declare readonly detail: ErrorDetails[C];
  /** Whether the host refused the operation (a reason), as against failing it. */
  declare readonly refused: boolean;
  /** One sentence saying what to do: for a refusal, else undefined. */
  declare readonly fix: string | undefined;
  /** The SQLSTATE, for a failure of kind `database`; else undefined. */
  declare readonly sqlstate: string | undefined;
  declare readonly name: "PlatformError";

  /**
   * The only way the SDK makes one: the constructor is private. It uses
   * `new this`, not the class's name: a class that names itself inside its
   * body is renamed (`_PlatformError`) by esbuild in a bundle, and then
   * `PlatformError.name` is not `PlatformError`.
   * @internal
   */
  static make<C extends ErrorCode>(
    key: symbol,
    code: C,
    detail: ErrorDetails[C],
    said: { readonly message: string; readonly refused: boolean; readonly fix?: string; readonly sqlstate?: string },
  ): PlatformError<C> {
    return new this(key, code, detail, said);
  }

  /** Whether `error` is a `PlatformError` of one of the codes: narrows its `code` and its `detail`. */
  static is<C extends ErrorCode>(error: unknown, ...codes: readonly [C, ...C[]]): error is PlatformError<C> {
    if (!(error instanceof this)) return false;
    const found: unknown = Reflect.get(error, "code");
    return codes.some((code) => code === found);
  }

  private constructor(
    key: symbol,
    code: C,
    detail: ErrorDetails[C],
    said: { readonly message: string; readonly refused: boolean; readonly fix?: string; readonly sqlstate?: string },
  ) {
    if (key !== MINT) {
      throw new TypeError(
        "PlatformError is made by the platform only: Application code cannot construct one. Catch it with `error instanceof PlatformError`.",
      );
    }
    super(said.message);
    Object.defineProperties(this, {
      code: { value: code, enumerable: true },
      detail: { value: Object.freeze(detail), enumerable: true },
      refused: { value: said.refused, enumerable: true },
      fix: { value: said.fix, enumerable: true },
      sqlstate: { value: said.sqlstate, enumerable: true },
    });
  }
}
Object.defineProperty(PlatformError.prototype, "name", { value: "PlatformError", writable: true, configurable: true });
