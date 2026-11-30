// Application code tells `application-disabled` apart by its code alone: the
// refusal has nothing else, no Resource (CONTRACT.md, "What Platform
// administrators see and stop: Requests in flight": the SDK's
// `RefusalDetail` type has `{ readonly reason: "application-disabled" }`).
import { PlatformError } from "@vm/sdk";

export function isDisabled(error: PlatformError): boolean {
  if (PlatformError.is(error, "application-disabled")) {
    const reason: "application-disabled" = error.detail.reason;
    return reason === "application-disabled";
  }
  return false;
}

export function resourceOf(error: PlatformError): unknown {
  if (PlatformError.is(error, "application-disabled")) {
    // @expect TS2339 Property 'resource' does not exist
    return error.detail.resource;
  }
  return undefined;
}
