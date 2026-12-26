// A harmless, fast Application for the tests of the initial CPU guard's
// setup (CONTRACT.md, "Initial CPU guard setup failures"): it prints a
// marker at the top level and another in its handler, and calls `whoami`
// in the handler, so that a test can tell whether any of its code ran.
//
//   GET <any path>  answers { marker: "cpu-guard", whoami }, after printing
//                   "cpu-guard: handled" and calling `whoami`

console.log("cpu-guard: loaded");

globalThis.default = {
  async fetch() {
    console.log("cpu-guard: handled");
    const whoami = await env.VM.invoke("whoami", {});
    return new Response(
      JSON.stringify({ marker: "cpu-guard", whoami }),
      { headers: { "content-type": "application/json" } },
    );
  },
};
