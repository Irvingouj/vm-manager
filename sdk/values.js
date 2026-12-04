// What crosses between Drizzle and the host's raw interface
// (blackbox/CONTRACT.md, "The SDK: Values" and "What Application code is
// given"): parameters as the raw interface
// takes them, and the values of a result as Drizzle's columns expect them.
//
// The host is asked for every value as the text Postgres printed, with each
// column's type (the raw interface's `values: "text"`). Values are then read
// as node-postgres with Drizzle's own type parsers reads them, so that
// Drizzle's columns map them as they do on node-postgres: booleans and the
// smaller numbers as themselves, `int8` and `numeric` as text, dates, times
// and intervals as text, `json` and `jsonb` as text (the column parses it, so
// a JSON string "123" is parsed once and stays a string), arrays as arrays
// of their elements read the same way. Pure functions, no host, no Drizzle.
import { ARRAY_TYPES, TYPE_BOOL, TYPE_FLOAT4, TYPE_FLOAT8, TYPE_INT2, TYPE_INT4, TYPE_OID } from "./vocabulary.js";
/** Whether `object` is an object that holds `key` itself, not through its prototype. */
export const hasOwn = (object, key) => object !== null && typeof object === "object" && Object.hasOwn(object, key);
/** The member `name` of `value` when it is an object, else undefined. */
export const memberOf = (value, name) => value !== null && typeof value === "object" ? Reflect.get(value, name) : undefined;
/**
 * The mark `defineApp` puts on what it gives, which `serve` looks for: a
 * default export without it registers no handler (blackbox/CONTRACT.md, "A
 * Version is made only of a bundle that loads: The SDK").
 */
export const APP_MARK = Symbol.for("vm.sdk.app");
/** Whether `value` is what `defineApp` gives. */
export const isApp = (value) => value !== null && typeof value === "object" && Object.getOwnPropertySymbols(value).includes(APP_MARK);
/** `Array.isArray`, as a guard for a list of unknown things (not of `any`). */
export const isList = (value) => Array.isArray(value);
// ---------------------------------------------------------------- parameters
/**
 * A parameter as the raw interface takes it: null, a string or a boolean.
 * Numbers and BigInts as their decimal text, a Date as its ISO instant, an
 * array as a Postgres array literal, bytes as `\x` hex, any other object as
 * JSON. The server reads each as its type in the statement.
 */
export function encodeParam(value) {
    if (value === null || value === undefined)
        return null;
    switch (typeof value) {
        case "string":
        case "boolean":
            return value;
        case "number":
            return String(value);
        case "bigint":
            return value.toString();
        case "object":
            if (value instanceof Date)
                return value.toISOString();
            if (Array.isArray(value))
                return arrayLiteral(value);
            if (value instanceof Uint8Array)
                return hex(value);
            return JSON.stringify(value);
        default:
            throw new TypeError(`a ${typeof value} cannot be sent to the database as a parameter`);
    }
}
/** A Postgres array literal: every element quoted, null as NULL, nested arrays nested. */
export function arrayLiteral(array) {
    let out = "{";
    for (let i = 0; i < array.length; i += 1) {
        if (i > 0)
            out += ",";
        const item = array[i];
        if (Array.isArray(item)) {
            out += arrayLiteral(item);
            continue;
        }
        const text = encodeParam(item);
        if (text === null) {
            out += "NULL";
        }
        else {
            out += `"${String(text).replace(/[\\"]/g, (c) => `\\${c}`)}"`;
        }
    }
    return `${out}}`;
}
function hex(bytes) {
    let out = "\\x";
    for (const byte of bytes)
        out += byte.toString(16).padStart(2, "0");
    return out;
}
// ---------------------------------------------------------------- results
// Type numbers: vocabulary.ts, generated from the host's own (tokio_postgres's).
/** Each array type's element type, for the types read as more than text (0: the elements stay text). */
const ELEMENT = new Map(ARRAY_TYPES);
/** One value as Postgres printed it (null for NULL), read as node-postgres with Drizzle's parsers would. */
export function decodeValue(type, text) {
    if (text === null)
        return null;
    switch (type) {
        case TYPE_BOOL:
            return text === "t" || text === "true";
        case TYPE_INT2:
        case TYPE_INT4:
        case TYPE_OID:
            return Number.parseInt(text, 10);
        case TYPE_FLOAT4:
        case TYPE_FLOAT8:
            return Number.parseFloat(text);
        default: {
            const element = ELEMENT.get(type);
            if (element === undefined)
                return text;
            return parseArray(text, (item) => decodeValue(element, item));
        }
    }
}
/**
 * Every row (one text or null for each column) read by the types of its
 * columns. Each row has a cell for each type: wire.ts checks it.
 */
export function decodeRows(types, rows) {
    return rows.map((row) => types.map((type, column) => decodeValue(type, row[column] ?? null)));
}
/** Rows as objects by column name, as node-postgres gives them when not asked for arrays. */
export function rowsAsObjects(columns, rows) {
    return rows.map((row) => {
        const object = {};
        columns.forEach((name, column) => {
            object[name] = row[column];
        });
        return object;
    });
}
/**
 * A Postgres array as it prints (`{a,"b c",NULL,{1,2}}`, maybe with
 * dimensions first: `[0:1]={...}`), each element given to `element` as its
 * text, or null for NULL. Quoted elements keep their commas, braces,
 * quotes and backslashes; an unquoted NULL is null, a quoted "NULL" is the
 * text.
 */
export function parseArray(text, element = (item) => item) {
    let i = 0;
    if (text[0] === "[") {
        const equals = text.indexOf("=");
        if (equals === -1)
            return text;
        i = equals + 1;
    }
    const parsed = parseLevel(text, i, element);
    return parsed === null ? text : parsed.value;
}
function parseLevel(text, start, element) {
    if (text[start] !== "{")
        return null;
    const items = [];
    let i = start + 1;
    if (text[i] === "}")
        return { value: items, end: i + 1 };
    for (;;) {
        if (text[i] === "{") {
            const inner = parseLevel(text, i, element);
            if (inner === null)
                return null;
            items.push(inner.value);
            i = inner.end;
        }
        else if (text[i] === '"') {
            let value = "";
            i += 1;
            while (i < text.length && text[i] !== '"') {
                if (text[i] === "\\")
                    i += 1;
                value += text[i] ?? "";
                i += 1;
            }
            if (i >= text.length)
                return null;
            i += 1;
            items.push(element(value));
        }
        else {
            let value = "";
            while (i < text.length && text[i] !== "," && text[i] !== "}") {
                if (text[i] === "\\")
                    i += 1;
                value += text[i] ?? "";
                i += 1;
            }
            items.push(value.toUpperCase() === "NULL" ? element(null) : element(value));
        }
        if (text[i] === ",") {
            i += 1;
        }
        else if (text[i] === "}") {
            return { value: items, end: i + 1 };
        }
        else {
            return null;
        }
    }
}
