import type { OperationError, OperationErrorKind, Refusal } from "./types.js";
/**
 * An operation the platform refused. Escaping `fetch`, it becomes the
 * response 403 with `{ refusal, fix }`. Only the platform makes one.
 */
export declare class Refused extends Error {
    /** Which condition failed, as the host gave it. */
    readonly refusal: Refusal;
    /** One sentence saying what to do. */
    readonly fix: string;
    readonly name: "Refused";
    private constructor();
}
/**
 * An operation that failed without being refused: Postgres refused or
 * failed the statement, the statement check refused it, a limit ended it,
 * or the database could not be reached. Escaping `fetch`, it is the
 * platform's fixed 500. Only the platform makes one.
 */
export declare class OperationFailed extends Error {
    /** The host's `error.kind` (`unknown` when the host's answer had none the SDK could read). */
    readonly kind: OperationErrorKind | "unknown";
    /** The SQLSTATE, when `kind` is `database`. */
    readonly code: string | undefined;
    /** The host's whole error object. */
    readonly detail: OperationError;
    readonly name: "OperationFailed";
    private constructor();
}
/** The `Refused` of the host's `{ refused: { refusal, fix } }`. */
export declare function refusedOf(refused: unknown): Refused;
/** The `OperationFailed` of the host's `{ error: { kind, ... } }`. */
export declare function failedOf(error: unknown): OperationFailed;
