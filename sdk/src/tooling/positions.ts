// `positions`: where a load's refusal is in the project (blackbox/CONTRACT.md,
// "A Version is made only of a bundle that loads: `vibe deploy`" and "The
// SDK"): the bundle's line and column, and every frame of the error's stack
// that names the bundle, read through the source map `bundle --map` wrote,
// with Node's own reader of source maps.

import { SourceMap } from "node:module";
import { isList, memberOf } from "../values.js";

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

/** A frame of a stack that names the bundle: `<anonymous>:<line>:<column>`. */
const FRAME = /<anonymous>:(\d+):(\d+)/g;

/** A place in the project. */
interface Origin {
  readonly file: string;
  readonly line: number;
  readonly column: number;
}

function numberOrNull(value: unknown): number | null {
  return typeof value === "number" && Number.isInteger(value) && value > 0 ? value : null;
}

/** What `text` asks, or null when it is not an object of that shape. */
export function readAsked(text: string): Asked | null {
  let parsed: unknown = null;
  try {
    const read: unknown = JSON.parse(text);
    parsed = read;
  } catch {
    return null;
  }
  if (parsed === null || typeof parsed !== "object" || isList(parsed)) return null;
  const error = memberOf(parsed, "error");
  return {
    line: numberOrNull(memberOf(parsed, "line")),
    column: numberOrNull(memberOf(parsed, "column")),
    error: typeof error === "string" ? error : null,
  };
}

/** `asked` mapped through the source map `mapText`. */
export function mapPositions(mapText: string, asked: Asked): Mapped {
  const payload: unknown = JSON.parse(mapText);
  const map = new SourceMap(payload);
  // `findOrigin` takes the nearest mapping at or before the place even on an
  // earlier line of the bundle, and then moves its line and column by the
  // difference (a column can come out below 1); here a place is mapped only
  // by a mapping on its own line of the bundle, as `findOrigin` maps it.
  const origin = (line: number, column: number): Origin | null => {
    const entry = map.findEntry(line - 1, column - 1);
    if (
      entry.originalSource === undefined ||
      entry.originalLine === undefined ||
      entry.originalColumn === undefined ||
      entry.generatedLine !== line - 1 ||
      entry.generatedColumn === undefined
    ) {
      return null;
    }
    const at = entry.originalColumn + (column - entry.generatedColumn);
    return at < 1 ? null : { file: entry.originalSource, line: entry.originalLine + 1, column: at };
  };
  const at = asked.line !== null && asked.column !== null ? origin(asked.line, asked.column) : null;
  // Only a frame of the stack is rewritten: a line after the first that
  // begins, after blanks, with `at `. The first line is the error's own
  // message and is said as the installation says it.
  const error =
    asked.error === null
      ? null
      : asked.error
          .split("\n")
          .map((text: string, n: number) =>
            n > 0 && text.trimStart().startsWith("at ")
              ? text.replace(FRAME, (whole: string, line: string, column: string) => {
                  const found = origin(Number(line), Number(column));
                  return found === null ? whole : `${found.file}:${found.line}:${found.column}`;
                })
              : text,
          )
          .join("\n");
  return { file: at?.file ?? null, line: at?.line ?? null, column: at?.column ?? null, error };
}
