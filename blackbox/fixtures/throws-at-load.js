// An Application whose top level throws while loading, before it registers
// a handler. The message holds a marker, and the throw comes from a function
// whose name the tests look for in the stack.
//
// Sent as it is, it throws at every load, the one at the deploy included:
// the program refuses it (`422` `load-threw`). With a line
// `const LOAD_FAILS_FROM_MS = <milliseconds since the epoch>;` put before
// it (`blackbox::load::LoadsThenFails`), it loads until that moment and
// throws at every load from then on: a Version made of it is a load that
// fails in a request (CONTRACT.md, "A Version is made only of a bundle that
// loads": a load has no request, so the time is all it can go by).

function failWhileLoadingInTheNamedFunction() {
  throw new Error("the secret message SECRET-LOAD-c3d9");
}

const failsFrom = typeof LOAD_FAILS_FROM_MS === "number" ? LOAD_FAILS_FROM_MS : 0;
if (Date.now() >= failsFrom) failWhileLoadingInTheNamedFunction();

globalThis.default = {
  fetch() {
    return new Response("loaded before the moment");
  },
};
