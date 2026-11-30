/** Why an operation was refused. */
export declare const REFUSAL_REASONS: readonly ["no-request", "unknown-operation", "not-own-database", "not-declared", "not-registered", "declared-lower", "no-grant", "grants-unknown", "log-unavailable", "application-disabled", "not-https", "platform-itself", "host-not-listed", "address-not-allowed"];
export type RefusalReason = (typeof REFUSAL_REASONS)[number];
/** The member of `REFUSAL_REASONS` that `word` is, or undefined. */
export declare function refusalReasonOf(word: unknown): RefusalReason | undefined;
/** What kind an operation's failure is. */
export declare const FAILURE_KINDS: readonly ["body-failed", "body-not-replayable", "database", "full", "invalid-key", "key-conflict", "limit", "malformed", "no-transaction", "not-reachable", "read-only-resource", "redirect", "statement", "transaction-aborted", "unavailable", "unreachable"];
export type FailureKind = (typeof FAILURE_KINDS)[number];
/** The member of `FAILURE_KINDS` that `word` is, or undefined. */
export declare function failureKindOf(word: unknown): FailureKind | undefined;
/** The bound a `limit` failure names. */
export declare const LIMIT_WORDS: readonly ["arguments", "bytes", "calls", "headers", "redirects", "rows", "time", "transactions"];
export type LimitWord = (typeof LIMIT_WORDS)[number];
/** The member of `LIMIT_WORDS` that `word` is, or undefined. */
export declare function limitWordOf(word: unknown): LimitWord | undefined;
/** Who made a change of the Change history. */
export declare const CHANGE_ACTORS: readonly ["user", "application", "migration"];
export type ChangeActor = (typeof CHANGE_ACTORS)[number];
/** The member of `CHANGE_ACTORS` that `word` is, or undefined. */
export declare function changeActorOf(word: unknown): ChangeActor | undefined;
/** What a change of structure that changed data was. */
export declare const STRUCTURE_WORDS: readonly ["column-type", "column-dropped", "table-dropped", "table-replaced", "table-rewritten", "enum-value-renamed", "partition-attached", "partition-detached"];
export type StructureWord = (typeof STRUCTURE_WORDS)[number];
/** The member of `STRUCTURE_WORDS` that `word` is, or undefined. */
export declare function structureWordOf(word: unknown): StructureWord | undefined;
/** Who an operation is made as. */
export declare const OPERATION_ACTORS: readonly ["user", "application"];
export type OperationActor = (typeof OPERATION_ACTORS)[number];
/** The member of `OPERATION_ACTORS` that `word` is, or undefined. */
export declare function operationActorOf(word: unknown): OperationActor | undefined;
/** Why the statement check refused a statement. */
export declare const STATEMENT_REASONS: readonly ["several-statements", "unparsed", "kind-not-allowed", "function-not-allowed", "relation-not-allowed"];
export type StatementReason = (typeof STATEMENT_REASONS)[number];
/** The member of `STATEMENT_REASONS` that `word` is, or undefined. */
export declare function statementReasonOf(word: unknown): StatementReason | undefined;
/** The kinds of Resource there are. */
export declare const RESOURCE_KINDS: readonly ["postgres", "storage"];
export type ResourceKind = (typeof RESOURCE_KINDS)[number];
/** The member of `RESOURCE_KINDS` that `word` is, or undefined. */
export declare function resourceKindOf(word: unknown): ResourceKind | undefined;
/** The levels of Access a Grant gives and a Manifest declares. */
export declare const ACCESS_LEVELS: readonly ["structure", "read", "write"];
export type AccessLevel = (typeof ACCESS_LEVELS)[number];
/** The member of `ACCESS_LEVELS` that `word` is, or undefined. */
export declare function accessLevelOf(word: unknown): AccessLevel | undefined;
/** The type numbers (Postgres's `pg_type.oid`) the SDK reads as more than text. */
export declare const TYPE_BOOL = 16;
export declare const TYPE_INT2 = 21;
export declare const TYPE_INT4 = 23;
export declare const TYPE_OID = 26;
export declare const TYPE_FLOAT4 = 700;
export declare const TYPE_FLOAT8 = 701;
/** Each array type read as an array: its number, and its element's (0: the elements stay text). */
export declare const ARRAY_TYPES: readonly (readonly [number, number])[];
