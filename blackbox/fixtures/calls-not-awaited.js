// An Application that makes host calls and does not await them, then answers
// at once (blackbox/tests/process_calls_not_awaited.rs; CONTRACT.md, "What
// the boundary does not change for a request": a call the code made is
// decided, awaited or not).
//
//   POST /small { count }   `count` times `env.VM.invoke("whoami", {})`, none
//                           awaited (a refusal or a failure is swallowed), then
//                           200 { started: count } in the same turn

// Two answers, each written whole: a raw fixture's own copy of a `json`
// helper is counted and only shrinks (sdk/boundaries.json, `rawFixtures`).
const JSON_TYPE = { "content-type": "application/json" };

globalThis.default = {
  async fetch(request) {
    const url = new URL(request.url);
    if (url.pathname === "/small") {
      const body = await request.json().catch(() => ({}));
      const count = Number(body.count || 1);
      for (let i = 0; i < count; i++) {
        env.VM.invoke("whoami", {}).catch(() => {});
      }
      return new Response(JSON.stringify({ started: count }), { headers: JSON_TYPE });
    }
    return new Response(JSON.stringify({ error: "no such route" }), {
      status: 404,
      headers: JSON_TYPE,
    });
  },
};
