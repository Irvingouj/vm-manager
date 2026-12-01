// An Application that prints many lines in one request (CONTRACT.md, "What
// an Application is handed": every call of console.log / info / warn /
// error / debug has its own `printed` record, in the order of the calls,
// however many and however fast; blackbox/tests/printing.rs).
//
// Every route is a GET and answers the text `done` (status 200) unless it
// says otherwise. `n` is the number of lines; `name` is a prefix.
//
// Routes:
//   /burst?n=              n calls of console.log in one synchronous loop,
//                          with the messages `line 0` ... `line <n-1>`
//   /spread?n=             the same messages over turns: a print, then
//                          `await Promise.resolve()`; the level goes round
//                          log, info, warn, error, debug
//   /named?name=&n=        n calls of console.log in one loop, with the
//                          messages `<name> 0` ... `<name> <n-1>`; the
//                          request lasts 300 ms after the loop, so that two
//                          requests overlap
//   /long?name=&n=&bytes= n calls of console.log in one loop, each message
//                          `<name> <i> ` padded with `x` to `bytes` bytes
//                          (ASCII), the request lasting 300 ms after the loop
//                          so that requests overlap; answers `done`
//   /print-then-throw?n=   n calls of console.log (`line 0` ...), then an
//                          uncaught Error

const LEVELS = ["log", "info", "warn", "error", "debug"];

const text = (body, status = 200) =>
  new Response(body, { status, headers: { "content-type": "text/plain" } });

function throwFromTheNamedFunction(message) {
  throw new Error(message);
}

globalThis.default = {
  async fetch(request) {
    const url = new URL(request.url);
    const n = Number(url.searchParams.get("n") || "0");
    switch (url.pathname) {
      case "/burst":
        for (let i = 0; i < n; i++) console.log(`line ${i}`);
        return text("done");
      case "/spread":
        for (let i = 0; i < n; i++) {
          console[LEVELS[i % LEVELS.length]](`line ${i}`);
          await Promise.resolve();
        }
        return text("done");
      case "/named": {
        const name = url.searchParams.get("name") || "x";
        for (let i = 0; i < n; i++) console.log(`${name} ${i}`);
        await new Promise((resolve) => setTimeout(resolve, 300));
        return text("done");
      }
      case "/long": {
        const name = url.searchParams.get("name") || "x";
        const bytes = Number(url.searchParams.get("bytes") || "100");
        for (let i = 0; i < n; i++) {
          const head = `${name} ${i} `;
          console.log(head + "x".repeat(Math.max(0, bytes - head.length)));
        }
        await new Promise((resolve) => setTimeout(resolve, 300));
        return text("done");
      }
      case "/print-then-throw":
        for (let i = 0; i < n; i++) console.log(`line ${i}`);
        throwFromTheNamedFunction("thrown after the prints");
        return text("not reached");
    }
    return text("no such route", 404);
  },
};
