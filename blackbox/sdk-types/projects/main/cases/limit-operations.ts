// "Limits per request: One request's calls, in all": the SDK's error for a
// call past `request-operations` is the error any other `limit` is, with
// the word `operations`, a word the SDK's types list from this ticket on.
// Red now if the SDK's `LimitWord` does not list `operations`.
import { type LimitWord, PlatformError } from "@vm/sdk";

export const operations: LimitWord = "operations";

export function pastTheCount(error: PlatformError): boolean {
  return PlatformError.is(error, "limit") && error.detail.limit === "operations";
}
