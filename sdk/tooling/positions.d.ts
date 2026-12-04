/** What is asked: the bundle's place (null when there is none) and the error's text. */
export interface Asked {
    readonly line: number | null;
    readonly column: number | null;
    readonly error: string | null;
}
/** What is answered: the place in the project (all null when it cannot be mapped) and the error's text with the project's places. */
export interface Mapped {
    readonly file: string | null;
    readonly line: number | null;
    readonly column: number | null;
    readonly error: string | null;
}
/** What `text` asks, or null when it is not an object of that shape. */
export declare function readAsked(text: string): Asked | null;
/** `asked` mapped through the source map `mapText`. */
export declare function mapPositions(mapText: string, asked: Asked): Mapped;
