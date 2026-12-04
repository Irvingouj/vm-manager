import { PlatformError } from "./errors.js";
import type { StructureChange } from "./types.js";
import { type ChangeActor } from "./vocabulary.js";
/**
 * What the SDK throws when the platform's answer is not what the contract
 * says: a `PlatformError` of the code `unreadable` (the SDK's own; not a
 * refusal and not a failure the host reported).
 */
export declare function unreadable(what: string): PlatformError<"unreadable">;
/** One text value of a row (Postgres's own print of it), or null. */
export type Cell = string | null;
/** A row: one cell for each column. */
export type Cells = readonly Cell[];
/** A result: its columns, each column's type OID, and the rows as text. */
export interface Table {
    readonly columns: readonly string[];
    readonly types: readonly number[];
    readonly rows: readonly Cells[];
}
/** The `ok` of `query` and `execute` asked with `values: "text"`. */
export declare function tableOf(answer: unknown): Table;
/** What every change has. */
export interface WireCommon {
    readonly id: string;
    readonly at: string;
    readonly userId: string;
    readonly application: string;
    readonly actor: ChangeActor;
    readonly request: string | null;
    readonly migration: string | null;
}
/** One change of the history, discriminated by `kind`. */
export type WireChange = WireCommon & ({
    readonly kind: "insert";
    readonly new: Cells;
} | {
    readonly kind: "update";
    readonly old: Cells;
    readonly new: Cells;
    readonly changed: readonly string[];
} | {
    readonly kind: "delete";
    readonly old: Cells;
} | {
    readonly kind: "structure";
    readonly structure: StructureChange;
});
/** The `ok` of `history` asked with `values: "text"`. */
export interface WireHistory {
    readonly columns: readonly string[];
    readonly types: readonly number[];
    readonly changes: readonly WireChange[];
}
/** The `ok` of `history`. `types` is always there: the SDK asks for text. */
export declare function historyOf(answer: unknown): WireHistory;
/** A file's metadata as the host answers it. */
export interface WireInfo {
    readonly key: string;
    readonly size: number;
    readonly contentType: string;
    readonly lastModified: string;
    readonly etag: string;
}
/** The metadata `storage.head`, `.put` and each file of `.list` answer. */
export declare function infoOf(value: unknown): WireInfo;
/** A file the host opened: its metadata, the bytes it holds, and the stream it feeds. */
export interface WireFile extends WireInfo {
    readonly range: {
        readonly offset: number;
        readonly length: number;
    };
    /**
     * Said only of a range given as a request's `Range` header, which the host
     * may have ignored: whether it read that range (`part`, also the whole
     * file asked for as one) or the whole file (`whole`).
     */
    readonly taking: "whole" | "part" | undefined;
    readonly body: ReadableStream<Uint8Array>;
}
/** The file `storage.get` answers. */
export declare function fileOf(value: unknown): WireFile;
/** A file whose condition did not hold: its metadata, and which condition. */
export interface WireUnserved extends WireInfo {
    readonly notServed: "not-modified" | "precondition-failed";
}
/** What `storage.get` answers when `not_served` is there, or undefined when it is not. */
export declare function unservedOf(value: unknown): WireUnserved | undefined;
/** A page of `storage.list`: files, folders, and where the next page starts. */
export interface WireList {
    readonly files: readonly WireInfo[];
    readonly folders: readonly string[];
    readonly cursor: string | null;
}
/** The `ok` of `storage.list`. */
export declare function listOf(value: unknown): WireList;
/** The `PlatformError` of the host's `{ refused: { refusal, fix } }`. */
export declare function refusedOf(answer: unknown): PlatformError;
/** The `PlatformError` of the host's `{ error: { kind, ... } }`. */
export declare function failedOf(answer: unknown): PlatformError;
/**
 * What an operation's answer gives: its `ok`, or the error it rejects with
 * (a refusal, a failure, or `unreadable` when the answer is none of the
 * three). The one reader of the answer's envelope.
 */
export declare function settle(answer: unknown): unknown;
/** The id of the transaction `tx.begin` answered (its `ok`), or `unreadable()`. */
export declare function beginOf(answer: unknown): string;
/**
 * The error of a rejected `fetch` of the platform, which marks a refusal
 * (`refused`) or a failure (`failure`) on what it throws (the engine's
 * prelude, ADR 0024): the `PlatformError` it is, or undefined for any other
 * rejection.
 */
export declare function rejectionOf(error: unknown): PlatformError | undefined;
