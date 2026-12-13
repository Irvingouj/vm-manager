/** Why an operation was refused. */
export declare const REFUSAL_REASONS: readonly ["no-request", "unknown-operation", "not-own-database", "not-declared", "not-registered", "declared-lower", "no-grant", "grants-unknown", "log-unavailable", "application-disabled", "not-https", "platform-itself", "host-not-listed", "address-not-allowed", "secret-unavailable"];
export type RefusalReason = (typeof REFUSAL_REASONS)[number];
/** Each member of `REFUSAL_REASONS` by name. */
export declare const RefusalReasonWords: {
    readonly noRequest: "no-request";
    readonly unknownOperation: "unknown-operation";
    readonly notOwnDatabase: "not-own-database";
    readonly notDeclared: "not-declared";
    readonly notRegistered: "not-registered";
    readonly declaredLower: "declared-lower";
    readonly noGrant: "no-grant";
    readonly grantsUnknown: "grants-unknown";
    readonly logUnavailable: "log-unavailable";
    readonly applicationDisabled: "application-disabled";
    readonly notHttps: "not-https";
    readonly platformItself: "platform-itself";
    readonly hostNotListed: "host-not-listed";
    readonly addressNotAllowed: "address-not-allowed";
    readonly secretUnavailable: "secret-unavailable";
};
/** The member of `REFUSAL_REASONS` that `word` is, or undefined. */
export declare function refusalReasonOf(word: unknown): RefusalReason | undefined;
/** What kind an operation's failure is. */
export declare const FAILURE_KINDS: readonly ["body-failed", "body-not-replayable", "database", "full", "invalid-key", "key-conflict", "limit", "malformed", "no-transaction", "not-reachable", "range-not-satisfiable", "read-only-resource", "redirect", "statement", "transaction-aborted", "unavailable", "unreachable"];
export type FailureKind = (typeof FAILURE_KINDS)[number];
/** Each member of `FAILURE_KINDS` by name. */
export declare const FailureKindWords: {
    readonly bodyFailed: "body-failed";
    readonly bodyNotReplayable: "body-not-replayable";
    readonly database: "database";
    readonly full: "full";
    readonly invalidKey: "invalid-key";
    readonly keyConflict: "key-conflict";
    readonly limit: "limit";
    readonly malformed: "malformed";
    readonly noTransaction: "no-transaction";
    readonly notReachable: "not-reachable";
    readonly rangeNotSatisfiable: "range-not-satisfiable";
    readonly readOnlyResource: "read-only-resource";
    readonly redirect: "redirect";
    readonly statement: "statement";
    readonly transactionAborted: "transaction-aborted";
    readonly unavailable: "unavailable";
    readonly unreachable: "unreachable";
};
/** The member of `FAILURE_KINDS` that `word` is, or undefined. */
export declare function failureKindOf(word: unknown): FailureKind | undefined;
/** The bound a `limit` failure names. */
export declare const LIMIT_WORDS: readonly ["arguments", "bytes", "calls", "headers", "operations", "redirects", "rows", "time", "transactions"];
export type LimitWord = (typeof LIMIT_WORDS)[number];
/** Each member of `LIMIT_WORDS` by name. */
export declare const LimitWordWords: {
    readonly arguments: "arguments";
    readonly bytes: "bytes";
    readonly calls: "calls";
    readonly headers: "headers";
    readonly operations: "operations";
    readonly redirects: "redirects";
    readonly rows: "rows";
    readonly time: "time";
    readonly transactions: "transactions";
};
/** The member of `LIMIT_WORDS` that `word` is, or undefined. */
export declare function limitWordOf(word: unknown): LimitWord | undefined;
/** What a change of the Change history was. */
export declare const CHANGE_KINDS: readonly ["insert", "update", "delete", "structure"];
export type ChangeKind = (typeof CHANGE_KINDS)[number];
/** Each member of `CHANGE_KINDS` by name. */
export declare const ChangeKindWords: {
    readonly insert: "insert";
    readonly update: "update";
    readonly delete: "delete";
    readonly structure: "structure";
};
/** The member of `CHANGE_KINDS` that `word` is, or undefined. */
export declare function changeKindOf(word: unknown): ChangeKind | undefined;
/** Who made a change of the Change history. */
export declare const CHANGE_ACTORS: readonly ["user", "application", "migration"];
export type ChangeActor = (typeof CHANGE_ACTORS)[number];
/** Each member of `CHANGE_ACTORS` by name. */
export declare const ChangeActorWords: {
    readonly user: "user";
    readonly application: "application";
    readonly migration: "migration";
};
/** The member of `CHANGE_ACTORS` that `word` is, or undefined. */
export declare function changeActorOf(word: unknown): ChangeActor | undefined;
/** What a change of structure that changed data was. */
export declare const STRUCTURE_WORDS: readonly ["column-type", "column-dropped", "table-dropped", "table-replaced", "table-rewritten", "enum-value-renamed", "partition-attached", "partition-detached"];
export type StructureWord = (typeof STRUCTURE_WORDS)[number];
/** Each member of `STRUCTURE_WORDS` by name. */
export declare const StructureWordWords: {
    readonly columnType: "column-type";
    readonly columnDropped: "column-dropped";
    readonly tableDropped: "table-dropped";
    readonly tableReplaced: "table-replaced";
    readonly tableRewritten: "table-rewritten";
    readonly enumValueRenamed: "enum-value-renamed";
    readonly partitionAttached: "partition-attached";
    readonly partitionDetached: "partition-detached";
};
/** The member of `STRUCTURE_WORDS` that `word` is, or undefined. */
export declare function structureWordOf(word: unknown): StructureWord | undefined;
/** Who an operation is made as. */
export declare const OPERATION_ACTORS: readonly ["user", "application"];
export type OperationActor = (typeof OPERATION_ACTORS)[number];
/** Each member of `OPERATION_ACTORS` by name. */
export declare const OperationActorWords: {
    readonly user: "user";
    readonly application: "application";
};
/** The member of `OPERATION_ACTORS` that `word` is, or undefined. */
export declare function operationActorOf(word: unknown): OperationActor | undefined;
/** Why the statement check refused a statement. */
export declare const STATEMENT_REASONS: readonly ["several-statements", "unparsed", "kind-not-allowed", "function-not-allowed", "relation-not-allowed"];
export type StatementReason = (typeof STATEMENT_REASONS)[number];
/** Each member of `STATEMENT_REASONS` by name. */
export declare const StatementReasonWords: {
    readonly severalStatements: "several-statements";
    readonly unparsed: "unparsed";
    readonly kindNotAllowed: "kind-not-allowed";
    readonly functionNotAllowed: "function-not-allowed";
    readonly relationNotAllowed: "relation-not-allowed";
};
/** The member of `STATEMENT_REASONS` that `word` is, or undefined. */
export declare function statementReasonOf(word: unknown): StatementReason | undefined;
/** The kinds of Resource there are. */
export declare const RESOURCE_KINDS: readonly ["postgres", "storage"];
export type ResourceKind = (typeof RESOURCE_KINDS)[number];
/** Each member of `RESOURCE_KINDS` by name. */
export declare const ResourceKindWords: {
    readonly postgres: "postgres";
    readonly storage: "storage";
};
/** The member of `RESOURCE_KINDS` that `word` is, or undefined. */
export declare function resourceKindOf(word: unknown): ResourceKind | undefined;
/** The levels of Access a Grant gives and a Manifest declares. */
export declare const ACCESS_LEVELS: readonly ["structure", "read", "write"];
export type AccessLevel = (typeof ACCESS_LEVELS)[number];
/** Each member of `ACCESS_LEVELS` by name. */
export declare const AccessLevelWords: {
    readonly structure: "structure";
    readonly read: "read";
    readonly write: "write";
};
/** The member of `ACCESS_LEVELS` that `word` is, or undefined. */
export declare function accessLevelOf(word: unknown): AccessLevel | undefined;
/** The rule of a Storage key an `invalid-key` failure names. */
export declare const KEY_RULES: readonly ["empty", "too-long", "too-deep", "empty-segment", "segment-too-long", "dot-segment", "character", "not-nfc", "reserved"];
export type KeyRule = (typeof KEY_RULES)[number];
/** Each member of `KEY_RULES` by name. */
export declare const KeyRuleWords: {
    readonly empty: "empty";
    readonly tooLong: "too-long";
    readonly tooDeep: "too-deep";
    readonly emptySegment: "empty-segment";
    readonly segmentTooLong: "segment-too-long";
    readonly dotSegment: "dot-segment";
    readonly character: "character";
    readonly notNfc: "not-nfc";
    readonly reserved: "reserved";
};
/** The member of `KEY_RULES` that `word` is, or undefined. */
export declare function keyRuleOf(word: unknown): KeyRule | undefined;
/** The type numbers (Postgres's `pg_type.oid`) the SDK reads as more than text. */
export declare const TYPE_BOOL = 16;
export declare const TYPE_INT2 = 21;
export declare const TYPE_INT4 = 23;
export declare const TYPE_OID = 26;
export declare const TYPE_FLOAT4 = 700;
export declare const TYPE_FLOAT8 = 701;
/** Each array type read as an array: its number, and its element's (0: the elements stay text). */
export declare const ARRAY_TYPES: readonly (readonly [number, number])[];
