// The advice of a new project's AGENTS.md (crates/vibe/template/AGENTS.md):
// "A call to any other host rejects with a `PlatformError` of code
// `host-not-listed`". This case is that sentence's content in code: a
// `fetch` to a host that is not listed rejects with it, and the code tells
// the reason apart by `error.code` with no cast. The four reasons of a call
// to the outside are in the SDK's `RefusalDetail` type, each with the call's
// `host` (CONTRACT.md, "Outbound calls: Who may call what").
import { PlatformError } from "@vm/sdk";

export async function callOut(url: string): Promise<Response> {
  try {
    return await fetch(url);
  } catch (error) {
    if (PlatformError.is(error, "host-not-listed")) {
      const host: string | null = error.detail.host;
      return new Response(`${host ?? "that host"} is not allowed: ${error.fix}`, { status: 502 });
    }
    throw error;
  }
}

export function hostOf(error: PlatformError): string | null | undefined {
  if (PlatformError.is(error, "not-https", "platform-itself", "host-not-listed", "address-not-allowed")) {
    const code: "not-https" | "platform-itself" | "host-not-listed" | "address-not-allowed" = error.code;
    const from: string | undefined = error.detail.redirected_from;
    return code === "not-https" && from !== undefined ? from : error.detail.host;
  }
  // Any refusal of a call to the outside may name the host too.
  if (PlatformError.is(error, "no-request", "log-unavailable", "application-disabled")) return error.detail.host;
  return undefined;
}

export function noGrantHasNoHost(error: PlatformError): unknown {
  if (PlatformError.is(error, "no-grant")) {
    // @expect TS2339 Property 'host' does not exist
    return error.detail.host;
  }
  return undefined;
}

export function unknownCodeIsRefused(error: PlatformError): boolean {
  // @expect TS2367 This comparison appears to be unintentional
  return error.code === "host-unlisted";
}
