// What the host answers, read once and checked (blackbox/CONTRACT.md, "The
// raw host interface", "Reading the Change history", "Storage"). Each wire
// shape has one parse here, and every other module of the SDK works with
// the typed result. An answer that is not the shape the contract promises
// is the platform's fault, not the Application's: the parse throws
// `unreadable()` (a `PlatformError` of the code `unreadable`: the SDK's own,
// not a refusal or a failure the host reported) and nothing goes on with a guess. The
// words of a closed set (a change's `kind`, its `actor`, a structure's
// `change`) are read against the host's words (vocabulary.ts, generated from
// the host's enums), so that a word the SDK does not know ends here too. A
// refusal's reason or a failure's kind it does not know (a platform newer than
// the SDK) is not a fault of the answer: it is the error code `unknown`, with
// the word and the host's whole object in its `detail`, and the operation is
// still refused or failed as the host said.
import { MINT, PlatformError } from "./errors.js";
import { isList, memberOf } from "./values.js";
import { accessLevelOf, changeActorOf, failureKindOf, limitWordOf, refusalReasonOf, resourceKindOf, statementReasonOf, structureWordOf, } from "./vocabulary.js";
const UNREADABLE = "the platform answered the operation with something the SDK cannot read";
/**
 * What the SDK throws when the platform's answer is not what the contract
 * says: a `PlatformError` of the code `unreadable` (the SDK's own; not a
 * refusal and not a failure the host reported).
 */
export function unreadable(what = UNREADABLE) {
    return PlatformError.make(MINT, "unreadable", { what }, { message: UNREADABLE, refused: false });
}
/** Whether `error` is the one `unreadable()` makes. */
export function isUnreadable(error) {
    return PlatformError.is(error, "unreadable");
}
/** A string, or `unreadable()`. */
function text(value) {
    if (typeof value !== "string")
        throw unreadable();
    return value;
}
/** A string or null, or `unreadable()`. */
function textOrNull(value) {
    return value === null ? null : text(value);
}
/** A list of strings, or `unreadable()`. */
function texts(value) {
    if (!isList(value))
        throw unreadable();
    return value.map(text);
}
/** A number, or `unreadable()`. */
function num(value) {
    if (typeof value !== "number")
        throw unreadable();
    return value;
}
/** A row of `width` cells, or `unreadable()`. */
function cells(value, width) {
    if (!isList(value) || value.length !== width)
        throw unreadable();
    return value.map((cell) => (cell === null ? null : text(cell)));
}
/**
 * The columns and their types of an answer asked with `values: "text"`:
 * `columns` strings, `types` one number for each.
 */
function head(answer) {
    const columns = texts(memberOf(answer, "columns"));
    const given = memberOf(answer, "types");
    if (!isList(given) || given.length !== columns.length)
        throw unreadable();
    return { columns, types: given.map(num) };
}
/** The `ok` of `query` and `execute` asked with `values: "text"`. */
export function tableOf(answer) {
    const { columns, types } = head(answer);
    const given = memberOf(answer, "rows");
    if (!isList(given))
        throw unreadable();
    return { columns, types, rows: given.map((row) => cells(row, columns.length)) };
}
/** The actor of a change, one of the host's words. */
function actorOf(value) {
    const actor = changeActorOf(value);
    if (actor === undefined)
        throw unreadable();
    return actor;
}
/** The `structure` of a change of structure, one member for each `change` word. */
function structureOf(value) {
    const field = (name) => text(memberOf(value, name));
    switch (structureWordOf(memberOf(value, "change"))) {
        case "column-type":
            return { change: "column-type", column: field("column"), from: field("from"), to: field("to") };
        case "column-dropped":
            return { change: "column-dropped", column: field("column") };
        case "table-dropped":
            return { change: "table-dropped" };
        case "table-replaced":
            return { change: "table-replaced" };
        case "table-rewritten":
            return { change: "table-rewritten" };
        case "enum-value-renamed":
            return {
                change: "enum-value-renamed",
                type: field("type"),
                from: field("from"),
                to: field("to"),
                columns: texts(memberOf(value, "columns")),
            };
        case "partition-attached":
            return { change: "partition-attached", partition: field("partition") };
        case "partition-detached":
            return { change: "partition-detached", partition: field("partition") };
        default:
            throw unreadable();
    }
}
/** One change of the history answer, of tables of `width` columns. */
function changeOf(value, width) {
    const field = (name) => memberOf(value, name);
    const common = {
        id: text(field("id")),
        at: text(field("at")),
        userId: text(field("user_id")),
        application: text(field("application")),
        actor: actorOf(field("actor")),
        request: textOrNull(field("request")),
        migration: textOrNull(field("migration")),
    };
    const none = (name) => {
        if (field(name) !== null)
            throw unreadable();
    };
    switch (field("kind")) {
        case "insert":
            none("old");
            none("changed");
            return { ...common, kind: "insert", new: cells(field("new"), width) };
        case "update":
            return {
                ...common,
                kind: "update",
                old: cells(field("old"), width),
                new: cells(field("new"), width),
                changed: texts(field("changed")),
            };
        case "delete":
            none("new");
            none("changed");
            return { ...common, kind: "delete", old: cells(field("old"), width) };
        case "structure":
            none("old");
            none("new");
            none("changed");
            return { ...common, kind: "structure", structure: structureOf(field("structure")) };
        default:
            throw unreadable();
    }
}
/** The `ok` of `history`. `types` is always there: the SDK asks for text. */
export function historyOf(answer) {
    const { columns, types } = head(answer);
    const given = memberOf(answer, "changes");
    if (!isList(given))
        throw unreadable();
    return { columns, types, changes: given.map((change) => changeOf(change, columns.length)) };
}
/** The metadata `storage.head`, `.put` and each file of `.list` answer. */
export function infoOf(value) {
    return {
        key: text(memberOf(value, "key")),
        size: num(memberOf(value, "size")),
        contentType: text(memberOf(value, "content_type")),
        lastModified: text(memberOf(value, "last_modified")),
    };
}
/**
 * Whether `value` is a stream: what the platform's glue makes of a file's
 * body is the engine's own stream, which is read by what it has (`locked`,
 * `getReader`) and not by the class it came from.
 */
function isStream(value) {
    return typeof memberOf(value, "getReader") === "function" && typeof memberOf(value, "locked") === "boolean";
}
/** The file `storage.get` answers. */
export function fileOf(value) {
    const body = memberOf(value, "body");
    if (!isStream(body))
        throw unreadable();
    return { ...infoOf(value), body };
}
/** The `ok` of `storage.list`. */
export function listOf(value) {
    const files = memberOf(value, "files");
    if (!isList(files))
        throw unreadable();
    const cursor = memberOf(value, "cursor");
    return {
        files: files.map(infoOf),
        folders: texts(memberOf(value, "folders")),
        cursor: textOrNull(cursor),
    };
}
// ------------------------------------------------------------ refusals and failures
/** The host's object as a plain record of its own members (a copy), or `unreadable()`. */
function recordOf(value) {
    if (value === null || typeof value !== "object" || Array.isArray(value))
        throw unreadable();
    return { ...value };
}
/** A string member, or undefined when it is not there; anything else is `unreadable()`. */
function optionalText(record, name) {
    const value = record[name];
    return value === undefined ? undefined : text(value);
}
/** An Access level member. */
function level(record, name) {
    const found = accessLevelOf(record[name]);
    if (found === undefined)
        throw unreadable();
    return found;
}
/** A Resource kind member that may be missing. */
function optionalKind(record, name) {
    const value = record[name];
    if (value === undefined)
        return undefined;
    const found = resourceKindOf(value);
    if (found === undefined)
        throw unreadable();
    return found;
}
/** What an outbound refusal says of the call: `host` (a string or null), and `redirected_from` when there is one. */
function outbound(record) {
    const host = record.host;
    if (host !== null && typeof host !== "string")
        throw unreadable();
    const from = optionalText(record, "redirected_from");
    return from === undefined ? { host } : { host, redirected_from: from };
}
/** The same, where the host may leave `host` out. */
function maybeOutbound(record) {
    return record.host === undefined && record.redirected_from === undefined ? {} : outbound(record);
}
/** What the host said of a refusal, typed for its reason; the host's other members are kept. */
function refusalDetailOf(reason, refusal) {
    const resource = () => text(refusal.resource);
    switch (reason) {
        case "no-request":
            return { ...refusal, reason, ...maybeOutbound(refusal) };
        case "unknown-operation":
            return { ...refusal, reason };
        case "not-own-database":
        case "grants-unknown":
            return { ...refusal, reason, resource: resource() };
        case "not-declared": {
            const kind = optionalKind(refusal, "kind");
            const other = optionalKind(refusal, "declared_kind");
            return {
                ...refusal,
                reason,
                resource: resource(),
                ...(kind === undefined ? {} : { kind }),
                ...(other === undefined ? {} : { declared_kind: other }),
            };
        }
        case "not-registered": {
            const kind = optionalKind(refusal, "kind");
            const other = optionalKind(refusal, "registered_kind");
            return {
                ...refusal,
                reason,
                resource: resource(),
                ...(kind === undefined ? {} : { kind }),
                ...(other === undefined ? {} : { registered_kind: other }),
            };
        }
        case "declared-lower":
            return { ...refusal, reason, resource: resource(), declared: level(refusal, "declared"), needed: level(refusal, "needed") };
        case "no-grant":
            return {
                ...refusal,
                reason,
                resource: resource(),
                user: text(refusal.user),
                needed: level(refusal, "needed"),
                held: refusal.held === null ? null : level(refusal, "held"),
                contact: text(refusal.contact),
            };
        case "log-unavailable": {
            const named = optionalText(refusal, "resource");
            return { ...refusal, reason, ...(named === undefined ? {} : { resource: named }), ...maybeOutbound(refusal) };
        }
        case "application-disabled":
            return { ...refusal, reason, ...maybeOutbound(refusal) };
        case "not-https":
        case "platform-itself":
        case "host-not-listed":
        case "address-not-allowed":
            return { ...refusal, reason, ...outbound(refusal) };
        case undefined:
            throw unreadable();
    }
}
/** An error whose word the SDK does not know: a newer platform than this SDK. */
function unknownWord(word, raw, refused, fix) {
    const said = typeof word === "string" ? word : null;
    return PlatformError.make(MINT, "unknown", { word: said, raw: Object.freeze(raw) }, { message: `unknown ${refused ? "refusal" : "failure"} ${said ?? "(no word)"}: this SDK is older than the platform`, refused, ...(fix === undefined ? {} : { fix }) });
}
/** The `PlatformError` of the host's `{ refused: { refusal, fix } }`. */
export function refusedOf(answer) {
    const refusal = recordOf(memberOf(answer, "refusal"));
    const given = memberOf(answer, "fix");
    const fix = typeof given === "string" ? given : "";
    const reason = refusalReasonOf(refusal.reason);
    if (reason === undefined)
        return unknownWord(refusal.reason, refusal, true, fix);
    const detail = refusalDetailOf(reason, refusal);
    return PlatformError.make(MINT, reason, detail, { message: `${reason}: ${fix}`, refused: true, fix });
}
/** What the host said of a failure, typed for its kind; the host's other members are kept. */
function failureDetailOf(kind, error) {
    const message = optionalText(error, "message");
    const common = { ...error, ...(message === undefined ? {} : { message }) };
    switch (kind) {
        case "database":
            return { ...common, kind, code: text(error.code) };
        case "limit": {
            const limit = limitWordOf(error.limit);
            return limit === undefined ? undefined : { ...common, kind, limit };
        }
        case "statement": {
            const reason = statementReasonOf(error.reason);
            if (reason === undefined)
                throw unreadable();
            return { ...common, kind, reason };
        }
        case "invalid-key":
            return { ...common, kind, rule: text(error.rule) };
        default:
            return { ...common, kind };
    }
}
/** The `PlatformError` of the host's `{ error: { kind, ... } }`. */
export function failedOf(answer) {
    const error = recordOf(answer);
    const kind = failureKindOf(error.kind);
    if (kind === undefined)
        return unknownWord(error.kind, error, false, undefined);
    const detail = failureDetailOf(kind, error);
    // A `limit` of a name this SDK does not know is the platform's newer word.
    if (detail === undefined)
        return unknownWord(error.limit, error, false, undefined);
    const sqlstate = detail.kind === "database" ? detail.code : undefined;
    const message = typeof detail.message === "string" ? `: ${detail.message}` : detail.kind === "limit" ? `: ${detail.limit}` : "";
    return PlatformError.make(MINT, kind, detail, {
        message: `${kind}${sqlstate === undefined ? "" : ` ${sqlstate}`}${message}`,
        refused: false,
        ...(sqlstate === undefined ? {} : { sqlstate }),
    });
}
