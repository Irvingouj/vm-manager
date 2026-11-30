// What the host answers, read once and checked (blackbox/CONTRACT.md, "The
// raw host interface", "Reading the Change history", "Storage"). Each wire
// shape has one parse here, and every other module of the SDK works with
// the typed result. An answer that is not the shape the contract promises
// is the platform's fault, not the Application's: the parse throws
// `unreadable()` (a plain `Error`, never a `Refused` or an `OperationFailed`,
// which are the host's own words) and nothing goes on with a guess. The
// words of a closed set (a change's `kind`, its `actor`, a structure's
// `change`) are read by a switch, so that a word the SDK does not know ends
// here too.
import { hasOwn, isList, memberOf } from "./values.js";
/** The errors `unreadable()` made, so that they can be known again. */
const made = new WeakSet();
/**
 * What the SDK throws when the platform's answer is not what the contract
 * says: a plain `Error`, neither a `Refused` nor an `OperationFailed`,
 * which are what the host itself answers.
 */
export function unreadable() {
    const error = new Error("the platform answered the operation with something the SDK cannot read");
    made.add(error);
    return error;
}
/** Whether `error` is one `unreadable()` made. */
export function isUnreadable(error) {
    return error instanceof Error && made.has(error);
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
function authorOf(value) {
    switch (value) {
        case "user":
        case "application":
        case "migration":
            return value;
        default:
            throw unreadable();
    }
}
/** The `structure` of a change of structure, one member for each `change` word. */
function structureOf(value) {
    const field = (name) => text(memberOf(value, name));
    if (!hasOwn(value, "change"))
        throw unreadable();
    switch (value.change) {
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
        actor: authorOf(field("actor")),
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
