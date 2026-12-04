// An Application whose top level throws while loading an Error whose message
// is 16 MiB of `a` (CONTRACT.md, "Limits per request: What the engine
// process holds for a request beside its memory is bounded": an error that
// ends a load has its `uncaught` record cut at 16,384 bytes). As
// `throws-at-load.js`: with a line `const LOAD_FAILS_FROM_MS = <ms>;` put
// before it (`blackbox::load::LoadsThenFails::bundle_of`), it loads until
// that moment and throws at every load from then on.

const failsFrom = typeof LOAD_FAILS_FROM_MS === "number" ? LOAD_FAILS_FROM_MS : 0;
if (Date.now() >= failsFrom) throw new Error("a".repeat(16 * 1024 * 1024));

globalThis.default = {
  fetch() {
    return new Response("loaded before the moment");
  },
};
