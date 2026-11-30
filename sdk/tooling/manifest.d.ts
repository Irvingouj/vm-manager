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
