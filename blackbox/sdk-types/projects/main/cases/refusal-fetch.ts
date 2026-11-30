// The advice of a new project's AGENTS.md (crates/vibe/template/AGENTS.md):
// "A call to any other host rejects with `Refused`, reason `host-not-listed`".
// This case is that sentence's content in code: a `fetch` to a host that is
// not listed rejects with `Refused`, and the code tells the reason apart by
// `refusal.reason` with no cast. The four reasons of a call to the outside
// are in the SDK's `Refusal` type, each with the call's `host` (CONTRACT.md,
// "Outbound calls: Who may call what").
import { Refused } from "@vm/sdk";

export async function callOut(url: string): Promise<Response> {
  try {
    return await fetch(url);
  } catch (error) {
    if (error instanceof Refused && error.refusal.reason === "host-not-listed") {
      const host: string | null = error.refusal.host;
      return new Response(`${host ?? "that host"} is not allowed: ${error.fix}`, { status: 502 });
    }
    throw error;
  }
}

export function hostOf(error: Refused): string | null | undefined {
  const refusal = error.refusal;
  switch (refusal.reason) {
    case "not-https":
    case "platform-itself":
    case "host-not-listed":
    case "address-not-allowed": {
      const reason: "not-https" | "platform-itself" | "host-not-listed" | "address-not-allowed" = refusal.reason;
      const from: string | undefined = refusal.redirected_from;
      return reason === "not-https" && from !== undefined ? from : refusal.host;
    }
    // Any refusal of a call to the outside may name the host too.
    case "no-request":
    case "log-unavailable":
    case "application-disabled":
      return refusal.host;
    default:
      return undefined;
  }
}

export function noGrantHasNoHost(error: Refused): unknown {
  const refusal = error.refusal;
  if (refusal.reason === "no-grant") {
    // @expect TS2339 Property 'host' does not exist
    return refusal.host;
  }
  return undefined;
}

export function unknownReasonIsRefused(error: Refused): boolean {
  // @expect TS2367 This comparison appears to be unintentional
  return error.refusal.reason === "host-unlisted";
}
