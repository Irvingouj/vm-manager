import { PgColumn, PgDialect } from "drizzle-orm/pg-core";
export declare function resultField<T>(field: T): T;
type Relation = Parameters<PgDialect["buildRelationalQueryWithoutPK"]>[0];
export declare class HostDialect extends PgDialect {
    buildRelationalQueryWithoutPK(args: Relation): import("drizzle-orm").BuildRelationalQueryResult<import("drizzle-orm/pg-core").PgTable<import("drizzle-orm/pg-core").TableConfig>, PgColumn<import("drizzle-orm").ColumnBaseConfig<import("drizzle-orm").ColumnDataType, string>, {}, {}>>;
}
export {};
