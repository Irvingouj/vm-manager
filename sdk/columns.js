// Drizzle 0.45.4's two result paths: prepared fields and relational
// selections. Keep decoder changes local to the query, including aliases.
import { is, sql } from "drizzle-orm";
import { PgArray, PgColumn, PgDialect } from "drizzle-orm/pg-core";
import { isList, parseArray } from "./values.js";
import { unreadable } from "./wire.js";
function decoder(column) {
    if (is(column, PgArray)) {
        const base = column.baseColumn;
        const read = decoder(base) ?? ((value) => base.mapFromDriverValue(value));
        return (value) => {
            const items = typeof value === "string" ? parseArray(value) : value;
            if (!isList(items))
                throw unreadable("expected a Postgres array");
            // PgArray otherwise passes SQL NULL to e.g. BigInt or Date.
            return items.map((item) => item === null ? null : read(item));
        };
    }
    if (column.columnType !== "PgDate" && column.columnType !== "PgTimestamp")
        return undefined;
    return (value) => {
        // Date.parse can silently discard the era or the seconds of an offset.
        if (typeof value !== "string" || /(?: BC|infinity|[+-]\d\d:\d\d:\d\d)$/.test(value)) {
            throw unreadable("the Postgres date or timestamp cannot be represented as a Date");
        }
        const date = column.mapFromDriverValue(value);
        if (!(date instanceof Date) || !Number.isFinite(date.getTime())) {
            throw unreadable("the Postgres date or timestamp is outside the Date range");
        }
        return date;
    };
}
export function resultField(field) {
    if (!is(field, PgColumn))
        return field;
    const read = decoder(field);
    if (!read)
        return field;
    // Keep the column's identity as a Column for Drizzle's outer join mapping.
    return new Proxy(field, {
        get(target, key) {
            return key === "mapFromDriverValue" ? read : Reflect.get(target, key);
        },
    });
}
// json_build_array would turn exact decimals into JS numbers, change the
// timestamp spelling, and leave JSON strings vulnerable to a second parse.
// Ask Postgres for text only where the column decoder needs that spelling.
function needsText(column) {
    if (is(column, PgArray))
        return needsText(column.baseColumn);
    return column.dataType === "bigint" || column.dataType === "json"
        || column.columnType === "PgNumeric" || column.columnType === "PgDate"
        || column.columnType === "PgDateString" || column.columnType === "PgTimestamp"
        || column.columnType === "PgTimestampString";
}
// Drizzle selects by inclusion if any column is true, otherwise by
// exclusion. Explicit columns: {} selects only extras and relations.
function selectedKeys({ tableConfig, queryConfig }) {
    const columns = tableConfig.columns;
    if (queryConfig === true || !queryConfig.columns)
        return Object.keys(columns);
    const flags = queryConfig.columns;
    const requested = Object.keys(flags).filter((key) => Object.hasOwn(columns, key) && flags[key] !== undefined);
    const included = requested.filter((key) => flags[key]);
    if (!requested.length || included.length)
        return included;
    return Object.keys(columns).filter((key) => flags[key] !== false);
}
function nestedProjection(input) {
    const keep = [];
    const text = new Map();
    for (const key of selectedKeys(input)) {
        const column = input.tableConfig.columns[key];
        if (is(column, PgColumn) && needsText(column))
            text.set(key, column);
        else
            keep.push(key);
    }
    if (!text.size)
        return { input, text };
    const config = input.queryConfig === true ? {} : input.queryConfig;
    const queryConfig = {
        ...config,
        columns: Object.fromEntries(keep.map((key) => [key, true])),
        extras(fields, operators) {
            const extras = typeof config.extras === "function" ? config.extras(fields, operators) : config.extras;
            const casts = Object.fromEntries(Array.from(text, ([key, column]) => [key, sql `${column}::text`.as(key)]));
            return { ...casts, ...extras };
        },
    };
    return { input: { ...input, queryConfig }, text };
}
export class HostDialect extends PgDialect {
    buildRelationalQueryWithoutPK(args) {
        // Drizzle recurses through this method for every level of `with`.
        const projection = args.nestedQueryRelation && nestedProjection(args);
        const built = super.buildRelationalQueryWithoutPK(projection?.input ?? args);
        for (const item of built.selection) {
            // Keep the cast in SQL but give the result mapper the original column.
            item.field = resultField(projection?.text.get(item.tsKey) ?? item.field);
        }
        return built;
    }
}
