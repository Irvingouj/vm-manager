// Application code tells `grants-unknown` apart as it does `no-grant`: the
// refusal names the Resource, a string, and nothing else (CONTRACT.md, "A
// write whose answer is lost": the SDK's `RefusalDetail` type has it).
import { PlatformError } from "@vm/sdk";

export function resourceOf(error: PlatformError): string | undefined {
  if (PlatformError.is(error, "grants-unknown")) {
    const resource: string = error.detail.resource;
    return resource;
  }
  return undefined;
}

export function heldOf(error: PlatformError): unknown {
  if (PlatformError.is(error, "grants-unknown")) {
    // @expect TS2339 Property 'held' does not exist
    return error.detail.held;
  }
  return undefined;
}
