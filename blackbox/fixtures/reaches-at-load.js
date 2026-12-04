// An Application whose top level, while it loads, tries what a request
// could reach, each in try/catch so that the load itself succeeds
// (CONTRACT.md, "A Version is made only of a bundle that loads": "The load
// can reach nothing a request could not, and less"): a `query` on the
// declared Resource `ledger`, a `storage.get` on the declared Resource
// `marketing`, and `fetch` of `LOAD_FETCH_URL` when a test defines that
// constant before this file (else of a host that is never listed).
//
// GET / answers { atLoad: { query, storage, fetch } }, each
// { answered } | { rejected: { message, refused } } | { threw }.

const fetchUrl =
  typeof LOAD_FETCH_URL === "string" ? LOAD_FETCH_URL : "https://never-listed.invalid/at-load";

const tries = {
  query: () => env.VM.invoke("query", { resource: "ledger", as: "user", sql: "select 1 as one" }),
  storage: () => env.VM.invoke("storage.get", { resource: "marketing", key: "at-load.txt" }),
  fetch: () => fetch(fetchUrl),
};

const atLoad = {};
for (const [name, attempt] of Object.entries(tries)) {
  try {
    atLoad[name] = Promise.resolve(attempt()).then(
      (answer) => ({ answered: answer instanceof Response ? { status: answer.status } : answer }),
      (e) => ({ rejected: { message: String((e && e.message) || e), refused: (e && e.refused) || null } }),
    );
  } catch (e) {
    atLoad[name] = Promise.resolve({ threw: String((e && e.message) || e) });
  }
}

globalThis.default = {
  async fetch() {
    const answers = {};
    for (const name of Object.keys(atLoad)) answers[name] = await atLoad[name];
    return new Response(JSON.stringify({ atLoad: answers }), {
      headers: { "content-type": "application/json" },
    });
  },
};
