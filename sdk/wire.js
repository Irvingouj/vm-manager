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
import { hasOwn, isList, memberOf } from "./values.js";
import { accessLevelOf, changeActorOf, ChangeKindWords, failureKindOf, keyRuleOf, limitWordOf, refusalReasonOf, resourceKindOf, statementReasonOf, structureWordOf, } from "./vocabulary.js";
const UNREADABLE = "the platform answered the operation with something the SDK cannot read";
/**
 * What the SDK throws when the platform's answer is not what the contract
 * says: a `PlatformError` of the code `unreadable` (the SDK's own; not a
 * refusal and not a failure the host reported).
 */
export function unreadable(what) {
    return PlatformError.make(MINT, "unreadable", { what }, { message: `${UNREADABLE}: ${what}`, refused: false });
}
/** A string, or `unreadable()`. */
function text(value, member) {
    if (typeof value !== "string")
        throw unreadable(`${member} is not a text`);
    return value;
}
/** A string or null, or `unreadable()`. */
function textOrNull(value, member) {
    return value === null ? null : text(value, member);
}
/** A list of strings, or `unreadable()`. */
function texts(value, member) {
    if (!isList(value))
        throw unreadable(`${member} is not a list`);
    return value.map((item) => text(item, `an item of ${member}`));
}
/** A number, or `unreadable()`. */
function num(value, member) {
    if (typeof value !== "number")
        throw unreadable(`${member} is not a number`);
    return value;
}
/** A row of `width` cells, or `unreadable()`. */
function cells(value, width, member) {
    if (!isList(value) || value.length !== width)
        throw unreadable(`${member} is not a row of ${width} cells`);
    return value.map((cell) => (cell === null ? null : text(cell, `a cell of ${member}`)));
}
/**
 * The columns and their types of an answer asked with `values: "text"`:
 * `columns` strings, `types` one number for each.
 */
function head(answer) {
    const columns = texts(memberOf(answer, "columns"), "columns");
    const given = memberOf(answer, "types");
    if (!isList(given) || given.length !== columns.length)
        throw unreadable("the types are not one number for each column");
    return { columns, types: given.map((type) => num(type, "a type of types")) };
}
/** The `ok` of `query` and `execute` asked with `values: "text"`. */
export function tableOf(answer) {
    const { columns, types } = head(answer);
    const given = memberOf(answer, "rows");
    if (!isList(given))
        throw unreadable("the rows are not a list");
    return { columns, types, rows: given.map((row) => cells(row, columns.length, "a row of rows")) };
}
/** The actor of a change, one of the host's words. */
function actorOf(value) {
    const actor = changeActorOf(value);
    if (actor === undefined)
        throw unreadable("a change has an actor that is not one of the host's words");
    return actor;
}
/** The `structure` of a change of structure, one member for each `change` word. */
function structureOf(value) {
    const field = (name) => text(memberOf(value, name), `the structure member ${name}`);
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
                columns: texts(memberOf(value, "columns"), "the structure member columns"),
            };
        case "partition-attached":
            return { change: "partition-attached", partition: field("partition") };
        case "partition-detached":
            return { change: "partition-detached", partition: field("partition") };
        default:
            throw unreadable("a change of structure has a change word that is not one of the host's words");
    }
}
/** One change of the history answer, of tables of `width` columns. */
function changeOf(value, width) {
    const field = (name) => memberOf(value, name);
    const common = {
        id: text(field("id"), "the change member id"),
        at: text(field("at"), "the change member at"),
        userId: text(field("user_id"), "the change member user_id"),
        application: text(field("application"), "the change member application"),
        actor: actorOf(field("actor")),
        request: textOrNull(field("request"), "the change member request"),
        migration: textOrNull(field("migration"), "the change member migration"),
    };
    const none = (name) => {
        if (field(name) !== null)
            throw unreadable(`a change has a member ${name} that must be null`);
    };
    switch (field("kind")) {
        case ChangeKindWords.insert:
            none("old");
            none("changed");
            return { ...common, kind: ChangeKindWords.insert, new: cells(field("new"), width, "the change member new") };
        case ChangeKindWords.update:
            return {
                ...common,
                kind: ChangeKindWords.update,
                old: cells(field("old"), width, "the change member old"),
                new: cells(field("new"), width, "the change member new"),
                changed: texts(field("changed"), "the change member changed"),
            };
        case ChangeKindWords.delete:
            none("new");
            none("changed");
            return { ...common, kind: ChangeKindWords.delete, old: cells(field("old"), width, "the change member old") };
        case ChangeKindWords.structure:
            none("old");
            none("new");
            none("changed");
            return { ...common, kind: ChangeKindWords.structure, structure: structureOf(field("structure")) };
        default:
            throw unreadable("a change has a kind that is not one of the host's words");
    }
}
/** The `ok` of `history`. `types` is always there: the SDK asks for text. */
export function historyOf(answer) {
    const { columns, types } = head(answer);
    const given = memberOf(answer, "changes");
    if (!isList(given))
        throw unreadable("the changes are not a list");
    return { columns, types, changes: given.map((change) => changeOf(change, columns.length)) };
}
/** The metadata `storage.head`, `.put` and each file of `.list` answer. */
export function infoOf(value) {
    return {
        key: text(memberOf(value, "key"), "the file member key"),
        size: num(memberOf(value, "size"), "the file member size"),
        contentType: text(memberOf(value, "content_type"), "the file member content_type"),
        lastModified: text(memberOf(value, "last_modified"), "the file member last_modified"),
        etag: text(memberOf(value, "etag"), "the file member etag"),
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
        throw unreadable("a file's body is not a stream");
    const range = memberOf(value, "range");
    const taking = memberOf(value, "taking");
    if (taking !== undefined && taking !== "whole" && taking !== "part")
        throw unreadable("the file member taking is not one of the host's words");
    return {
        ...infoOf(value),
        range: { offset: num(memberOf(range, "offset"), "the range member offset"), length: num(memberOf(range, "length"), "the range member length") },
        taking,
        body,
    };
}
/** What `storage.get` answers when `not_served` is there, or undefined when it is not. */
export function unservedOf(value) {
    const said = memberOf(value, "not_served");
    if (said === undefined)
        return undefined;
    if (said !== "not-modified" && said !== "precondition-failed")
        throw unreadable("the file member not_served is not one of the host's words");
    return { ...infoOf(value), notServed: said };
}
/** The `ok` of `storage.list`. */
export function listOf(value) {
    const files = memberOf(value, "files");
    if (!isList(files))
        throw unreadable("the files of a list are not a list");
    const cursor = memberOf(value, "cursor");
    return {
        files: files.map(infoOf),
        folders: texts(memberOf(value, "folders"), "the list member folders"),
        cursor: textOrNull(cursor, "the list member cursor"),
    };
}
// ------------------------------------------------------------ refusals and failures
/** The host's object as a plain record of its own members (a copy), or `unreadable()`. */
function recordOf(value) {
    if (value === null || typeof value !== "object" || Array.isArray(value))
        throw unreadable("a refusal or a failure is not an object");
    return { ...value };
}
/** A string member, or undefined when it is not there; anything else is `unreadable()`. */
function optionalText(record, name) {
    const value = record[name];
    return value === undefined ? undefined : text(value, `the refusal member ${name}`);
}
/**
 * The member `through` of a `no-grant`: null, or an object with exactly one
 * member, `user` (a text) or `everyone` (`true`), or exactly the two members
 * `group` (a text) and `source` (`directory` or `platform`); anything else is
 * `unreadable()`.
 */
function holder(value) {
    if (value === null)
        return null;
    if (typeof value !== "object" || Array.isArray(value))
        throw unreadable("the refusal member through is not an object or null");
    const members = Object.keys(value);
    if (hasOwn(value, "group")) {
        if (members.length !== 2 || !hasOwn(value, "source"))
            throw unreadable("the refusal member through names a group without exactly its source beside it");
        const source = memberOf(value, "source");
        if (source !== "directory" && source !== "platform")
            throw unreadable("the member source of through is neither directory nor platform");
        return Object.freeze({ group: text(memberOf(value, "group"), "the member group of through"), source });
    }
    if (members.length !== 1)
        throw unreadable("the refusal member through has not exactly one member");
    if (hasOwn(value, "user"))
        return Object.freeze({ user: text(memberOf(value, "user"), "the member user of through") });
    if (hasOwn(value, "everyone") && memberOf(value, "everyone") === true)
        return Object.freeze({ everyone: true });
    throw unreadable("the refusal member through names no user, group or everyone");
}
/** An Access level member. */
function level(record, name) {
    const found = accessLevelOf(record[name]);
    if (found === undefined)
        throw unreadable(`a member ${name} is not an Access level`);
    return found;
}
/** A Resource kind member that may be missing. */
function optionalKind(record, name) {
    const value = record[name];
    if (value === undefined)
        return undefined;
    const found = resourceKindOf(value);
    if (found === undefined)
        throw unreadable(`a member ${name} is not a Resource kind`);
    return found;
}
/** What an outbound refusal says of the call: `host` (a string or null), and `redirected_from` when there is one. */
function outbound(record) {
    const host = record["host"];
    if (host !== null && typeof host !== "string")
        throw unreadable("an outbound refusal has a host that is neither a text nor null");
    const from = optionalText(record, "redirected_from");
    return from === undefined ? { host } : { host, redirected_from: from };
}
/** The same, where the host may leave `host` out. */
function maybeOutbound(record) {
    return record["host"] === undefined && record["redirected_from"] === undefined ? {} : outbound(record);
}
/** What the host said of a refusal, typed for its reason; the host's other members are kept. */
function refusalDetailOf(reason, refusal) {
    const resource = () => text(refusal["resource"], "the refusal member resource");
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
        case "no-grant": {
            const held = refusal["held"] === null ? null : level(refusal, "held");
            const through = holder(refusal["through"]);
            // A Grant held is held through someone, and none is held through
            // nobody: the two are null together or there together.
            if ((held === null) !== (through === null))
                throw unreadable("the refusal members held and through are not both null or both there");
            return {
                ...refusal,
                reason,
                resource: resource(),
                user: text(refusal["user"], "the refusal member user"),
                needed: level(refusal, "needed"),
                held,
                through,
                contact: text(refusal["contact"], "the refusal member contact"),
            };
        }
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
        case "secret-unavailable":
            return { ...refusal, reason, ...outbound(refusal) };
        case undefined:
            throw unreadable("a refusal has no reason the SDK can read");
    }
}
/**
 * An error the SDK cannot type: a word it does not know (a newer platform
 * than this SDK), or a word it knows with members that are not the shape the
 * contract gives (`why` says what was wrong). It stays a refusal or a failure
 * as the host said (`refused`): a refusal still ends a `fetch` as the 403.
 */
function unknownWord(word, raw, refused, fix, why) {
    const said = typeof word === "string" ? word : null;
    const what = refused ? "refusal" : "failure";
    const message = why === undefined
        ? `unknown ${what} ${said ?? "(no word)"}: this SDK is older than the platform`
        : `${what} ${said ?? "(no word)"} is not the shape the platform promises: ${why}`;
    return PlatformError.make(MINT, "unknown", { word: said, raw: Object.freeze(raw) }, { message, refused, ...(fix === undefined ? {} : { fix }) });
}
/** What was wrong, when `error` is the SDK's own `unreadable`; else it is thrown again. */
function whyUnreadable(error) {
    if (PlatformError.is(error, "unreadable"))
        return error.detail.what;
    throw error;
}
/** The `PlatformError` of the host's `{ refused: { refusal, fix } }`. */
export function refusedOf(answer) {
    const refusal = recordOf(memberOf(answer, "refusal"));
    const given = memberOf(answer, "fix");
    const fix = typeof given === "string" ? given : "";
    const reason = refusalReasonOf(refusal["reason"]);
    if (reason === undefined)
        return unknownWord(refusal["reason"], refusal, true, fix);
    let detail;
    try {
        detail = refusalDetailOf(reason, refusal);
    }
    catch (error) {
        return unknownWord(reason, refusal, true, fix, whyUnreadable(error));
    }
    return PlatformError.make(MINT, reason, detail, { message: `${reason}: ${fix}`, refused: true, fix });
}
/** What the host said of a failure, typed for its kind; the host's other members are kept. */
function failureDetailOf(kind, error) {
    const message = optionalText(error, "message");
    const common = { ...error, ...(message === undefined ? {} : { message }) };
    switch (kind) {
        case "database":
            return { ...common, kind, code: text(error["code"], "the failure member code") };
        case "limit": {
            const limit = limitWordOf(error["limit"]);
            return limit === undefined ? undefined : { ...common, kind, limit };
        }
        case "statement": {
            const reason = statementReasonOf(error["reason"]);
            if (reason === undefined)
                throw unreadable("a statement failure has a reason that is not one of the host's words");
            return { ...common, kind, reason };
        }
        case "range-not-satisfiable":
            return { ...common, kind, size: num(error["size"], "the failure member size") };
        case "invalid-key":
            const rule = keyRuleOf(error["rule"]);
            if (rule === undefined)
                throw unreadable("an invalid-key failure has a rule that is not one of the host's words");
            return { ...common, kind, rule };
        default:
            return { ...common, kind };
    }
}
/** The `PlatformError` of the host's `{ error: { kind, ... } }`. */
export function failedOf(answer) {
    const error = recordOf(answer);
    const kind = failureKindOf(error["kind"]);
    if (kind === undefined)
        return unknownWord(error["kind"], error, false, undefined);
    let detail;
    try {
        detail = failureDetailOf(kind, error);
    }
    catch (thrown) {
        return unknownWord(kind, error, false, undefined, whyUnreadable(thrown));
    }
    // A `limit` of a name this SDK does not know is the platform's newer word.
    if (detail === undefined)
        return unknownWord(error["limit"], error, false, undefined);
    const sqlstate = detail.kind === "database" ? detail.code : undefined;
    const message = typeof detail.message === "string" ? `: ${detail.message}` : detail.kind === "limit" ? `: ${detail.limit}` : "";
    return PlatformError.make(MINT, kind, detail, {
        message: `${kind}${sqlstate === undefined ? "" : ` ${sqlstate}`}${message}`,
        refused: false,
        ...(sqlstate === undefined ? {} : { sqlstate }),
    });
}
/**
 * What an operation's answer gives: its `ok`, or the error it rejects with
 * (a refusal, a failure, or `unreadable` when the answer is none of the
 * three). The one reader of the answer's envelope.
 */
export function settle(answer) {
    if (hasOwn(answer, "ok"))
        return answer["ok"];
    if (hasOwn(answer, "refused"))
        throw refusedOf(answer["refused"]);
    if (hasOwn(answer, "error"))
        throw failedOf(answer["error"]);
    throw unreadable("the answer is none of ok, refused and error");
}
/** The id of the transaction `tx.begin` answered (its `ok`), or `unreadable()`. */
export function beginOf(answer) {
    const id = memberOf(answer, "tx");
    if (typeof id !== "string")
        throw unreadable("the answer of tx.begin has no tx that is a text");
    return id;
}
/**
 * The error of a rejected `fetch` of the platform, which marks a refusal
 * (`refused`) or a failure (`failure`) on what it throws (the engine's
 * prelude, ADR 0024): the `PlatformError` it is, or undefined for any other
 * rejection.
 */
export function rejectionOf(error) {
    const refused = memberOf(error, "refused");
    const failure = memberOf(error, "failure");
    if (refused !== undefined && refused !== null)
        return refusedOf(refused);
    if (failure !== undefined && failure !== null)
        return failedOf(failure);
    return undefined;
}
