// Calls the outside with `fetch` through the SDK (blackbox/tests/outbound_sdk.rs;
// CONTRACT.md "Outbound calls: What Application code does"). With the SDK a
// refusal or failure rejects with a `PlatformError` (`refused` tells which); one that
// escapes the handler is the `403` with `{ refusal, fix }` or the platform's
// fixed `500`.
//
//   GET /caught?url=    the call's rejection described: { isRefused, isFailed,
//                       name, refusal, fix, kind, detail } (or { status })
//   GET /escape?url=    the call not caught
//   GET /caught-twice?url=
//                       two calls of `fetch`, each caught; the second's
//                       rejection described as /caught describes it
//                       (blackbox/tests/limits_sdk.rs)
import { defineApp, PlatformError } from "@vm/sdk";
import manifest from "../manifest.ts";

export default defineApp(manifest, {
  async fetch(request) {
    const url = new URL(request.url);
    const target = url.searchParams.get("url") ?? "";
    switch (url.pathname) {
      case "/caught":
      case "/caught-twice": {
        try {
          if (url.pathname === "/caught-twice") await fetch(target).catch(() => null);
          const answer = await fetch(target);
          return Response.json({ status: answer.status, text: await answer.text() });
        } catch (e) {
          // What a rejection of any other kind carries is read as it is: the
          // platform's marks (`refused`, `failure`) are not on a PlatformError.
          const loose: Record<string, unknown> = e instanceof Error ? Object.fromEntries(Object.entries(e)) : {};
          const sdk = e instanceof PlatformError ? e : null;
          return Response.json({
            isRefused: sdk !== null && sdk.refused,
            isFailed: sdk !== null && !sdk.refused,
            isError: e instanceof Error,
            name: e instanceof Error ? e.name : null,
            errorCode: sdk?.code ?? null,
            refusal: sdk?.refused ? sdk.detail : (loose["refusal"] ?? null),
            fix: sdk?.fix ?? loose["fix"] ?? null,
            kind: sdk !== null && !sdk.refused ? sdk.code : (loose["kind"] ?? null),
            detail: sdk !== null && !sdk.refused ? sdk.detail : (loose["detail"] ?? null),
            refused: sdk === null ? (loose["refused"] ?? null) : null,
            failure: sdk === null ? (loose["failure"] ?? null) : null,
          });
        }
      }
      case "/escape": {
        const answer = await fetch(target);
        return Response.json({ escaped: false, status: answer.status });
      }
      default:
        return Response.json({ route: url.pathname }, { status: 404 });
    }
  },
});
