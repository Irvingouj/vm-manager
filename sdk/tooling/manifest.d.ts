import type { DeclaredAccess, ResourceKind } from "../types.js";
/** What `readManifest` answers when the Manifest is taken: what the command prints. */
export interface TakenManifest {
    readonly name: string;
    readonly description: string;
    readonly declared_access: {
        readonly resources: Readonly<Record<string, {
            readonly kind: ResourceKind;
            readonly access: DeclaredAccess;
        }>>;
        readonly secrets?: readonly string[];
        readonly jobs?: readonly string[];
    };
    /** Present only when the Manifest has `static` ("Static files: The Manifest"). */
    readonly static?: {
        readonly directory: string;
        readonly not_found: "handler" | "single-page-application";
    };
}
/** Why the Manifest cannot be taken, and where. */
export interface ManifestProblem {
    readonly reason: string;
    readonly message: string;
    readonly file: string;
    readonly line: number | null;
    readonly column: number | null;
}
export type ManifestRead = {
    readonly manifest: TakenManifest;
} | {
    readonly error: ManifestProblem;
};
/**
 * Reads `<project>/manifest.ts`. Answers `{ manifest }` (what the command
 * prints) or `{ error }` (`{ reason, message, file, line, column }`).
 */
export declare function readManifest(project: string): ManifestRead;
/** What the platform's API would say of an Application's name: taken, not a name, or one of its own. */
export type NameVerdict = {
    readonly verdict: "valid";
} | {
    readonly verdict: "invalid";
    readonly why: string;
} | {
    readonly verdict: "reserved";
    readonly why: string;
};
/**
 * Whether the platform's API would take `name` as an Application's name
 * (`registry::check_name`, which decides): the same verdict for the same
 * name, held by `wire-samples.json`'s `names`, which the host's own check
 * makes and `sdk/check.js` reads.
 */
export declare function checkName(name: string): NameVerdict;
