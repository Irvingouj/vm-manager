/** Whether `object` is an object that holds `key` itself, not through its prototype. */
export declare const hasOwn: (object: unknown, key: string) => object is Record<string, unknown>;
/** The member `name` of `value` when it is an object, else undefined. */
export declare const memberOf: (value: unknown, name: string) => unknown;
/**
 * The mark `defineApp` puts on what it gives, which `serve` looks for: a
 * default export without it registers no handler (blackbox/CONTRACT.md, "A
 * Version is made only of a bundle that loads: The SDK").
 */
export declare const APP_MARK: unique symbol;
/** Whether `value` is what `defineApp` gives. */
export declare const isApp: (value: unknown) => boolean;
/** `Array.isArray`, as a guard for a list of unknown things (not of `any`). */
export declare const isList: (value: unknown) => value is readonly unknown[];
/**
 * A parameter as the raw interface takes it: null, a string or a boolean.
 * Numbers and BigInts as their decimal text, a Date as its ISO instant, an
 * array as a Postgres array literal, bytes as `\x` hex, any other object as
 * JSON. The server reads each as its type in the statement.
 */
export declare function encodeParam(value: unknown): string | boolean | null;
/** A Postgres array literal: every element quoted, null as NULL, nested arrays nested. */
export declare function arrayLiteral(array: readonly unknown[]): string;
/** One value as Postgres printed it (null for NULL), read as node-postgres with Drizzle's parsers would. */
export declare function decodeValue(type: number, text: string | null): unknown;
/**
 * Every row (one text or null for each column) read by the types of its
 * columns. Each row has a cell for each type: wire.ts checks it.
 */
export declare function decodeRows(types: readonly number[], rows: readonly (readonly (string | null)[])[]): unknown[][];
/** Rows as objects by column name, as node-postgres gives them when not asked for arrays. */
export declare function rowsAsObjects(columns: readonly string[], rows: readonly (readonly unknown[])[]): Record<string, unknown>[];
/**
 * A Postgres array as it prints (`{a,"b c",NULL,{1,2}}`, maybe with
 * dimensions first: `[0:1]={...}`), each element given to `element` as its
 * text, or null for NULL. Quoted elements keep their commas, braces,
 * quotes and backslashes; an unquoted NULL is null, a quoted "NULL" is the
 * text.
 */
export declare function parseArray(text: string, element?: (item: string | null) => unknown): unknown;
