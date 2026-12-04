import ts from "typescript";
/** A statement of a library file and where it is, as globals.ts takes it. */
export interface Statement {
    statement: ts.Statement;
    readonly source: ts.SourceFile;
    readonly order: number;
}
/** The statements of the library by name: types (interfaces and aliases) and values. */
export type ByName = Map<string, {
    types: Statement[];
    values: Statement[];
}>;
/** Leaves out the members of `globals-members-omitted.json` (the file `file`). */
export declare function omitMembers(byName: ByName, file: string): void;
/** Narrows the unions of `globals-narrowed.json` (the file `file`). */
export declare function narrowUnions(byName: ByName, file: string): void;
