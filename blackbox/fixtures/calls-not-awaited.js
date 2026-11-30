// An Application that makes host calls and does not await them, then answers
// at once (blackbox/tests/process_calls_not_awaited.rs; CONTRACT.md, "What
// the boundary does not change for a request": a call the code made is
// decided, awaited or not).
//
//   POST /small { count }   `count` times `env.VM.invoke("whoami", {})`, none
//                           awaited (a refusal or a failure is swallowed), then
//                           200 { started: count } in the same turn

const json = (value, status = 200) =>
  new Response(JSON.stringify(value), {
    status,
    headers: { "content-type": "application/json" },
  });

globalThis.default = {
  async fetch(request) {
    const url = new URL(request.url);
    if (url.pathname === "/small") {
      const body = await request.json().catch(() => ({}));
      const count = Number(body.count || 1);
      for (let i = 0; i < count; i++) {
        env.VM.invoke("whoami", {}).catch(() => {});
      }
      return json({ started: count });
    }
    return json({ error: "no such route" }, 404);
  },
};
