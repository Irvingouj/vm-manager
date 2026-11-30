import type { ErrorCode, ErrorDetails } from "./types.js";
/** The key a `PlatformError` is made with. Not reachable from Application code. */
export declare const MINT: unique symbol;
/**
 * What an operation rejects with: the host refused it, or it failed, or the
 * SDK could not read the host's answer. Escaping `fetch`, a refusal becomes
 * the response 403 with `{ refusal, fix }`; any other is an uncaught error
 * (the platform's fixed 500). Only the platform makes one.
 */
export declare class PlatformError<C extends ErrorCode = ErrorCode> extends Error {
    /** The host's refusal reason or failure kind, or `unreadable` or `unknown`: the SDK's own. */
    readonly code: C;
    /** What the host said of that code (the host's object, typed for it). */
    readonly detail: ErrorDetails[C];
    /** Whether the host refused the operation (a reason), as against failing it. */
    readonly refused: boolean;
    /** One sentence saying what to do: for a refusal, else undefined. */
    readonly fix: string | undefined;
    /** The SQLSTATE, for a failure of kind `database`; else undefined. */
    readonly sqlstate: string | undefined;
    readonly name: "PlatformError";
    /** Whether `error` is a `PlatformError` of one of the codes: narrows its `code` and its `detail`. */
    static is<C extends ErrorCode>(error: unknown, ...codes: readonly [C, ...C[]]): error is PlatformError<C>;
    private constructor();
}
