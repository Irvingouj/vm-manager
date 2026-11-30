// What an OperationFailed is, told apart by the host's words (CONTRACT.md:
// `kind` and, for a `limit`, `limit`): both are unions of the words the host
// says, so a misspelt word does not compile.
import { type LimitWord, type OperationErrorKind, OperationFailed } from "@vm/sdk";

export function describeFailure(error: OperationFailed): string {
  const kind: OperationErrorKind | "unknown" = error.kind;
  if (error.detail.kind === "limit") {
    const limit: LimitWord | undefined = error.detail.limit;
    return `${kind}: ${limit ?? "?"}`;
  }
  if (error.kind === "database") {
    const sqlstate: string | undefined = error.code;
    return sqlstate ?? "database";
  }
  return kind;
}

export function misspelt(error: OperationFailed): boolean {
  // @expect TS2367 This comparison appears to be unintentional
  return error.kind === "unavailble";
}
