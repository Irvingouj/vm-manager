// What a failure is, told apart by the host's words (CONTRACT.md: `kind`
// and, for a `limit`, `limit`): the code is a union of the words the host
// says, and the detail is typed for it, so a misspelt word does not compile.
import { type ErrorCode, type LimitWord, PlatformError } from "@vm/sdk";

export function describeFailure(error: PlatformError): string {
  const code: ErrorCode = error.code;
  if (PlatformError.is(error, "limit")) {
    const limit: LimitWord = error.detail.limit;
    return `${code}: ${limit}`;
  }
  if (PlatformError.is(error, "database")) {
    const sqlstate: string = error.detail.code;
    return sqlstate;
  }
  return code;
}

export function sqlstateIsOptional(error: PlatformError): string | undefined {
  return error.sqlstate;
}

export function misspelt(error: PlatformError): boolean {
  // @expect TS2367 This comparison appears to be unintentional
  return error.code === "unavailble";
}

export function limitNameMisspelt(error: PlatformError): boolean {
  if (PlatformError.is(error, "limit")) {
    // @expect TS2367 This comparison appears to be unintentional
    return error.detail.limit === "rowz";
  }
  return false;
}

export function aCodeOfTheSdksOwn(error: PlatformError): string | undefined {
  if (PlatformError.is(error, "unreadable")) return error.detail.what;
  if (PlatformError.is(error, "unknown")) return error.detail.word ?? undefined;
  return undefined;
}
