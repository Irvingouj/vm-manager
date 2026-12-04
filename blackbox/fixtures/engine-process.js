// An Application for the tests of "Each Application's code runs in a process
// of its own" (CONTRACT.md, ticket #100). It holds a marker of its own (the
// tests look for it in the memory of the engine process, so that the search
// is known to find what is there) and ends in the ways a request can end.
//
//   GET  /plain        200 { plain: true }
//   GET  /wait?ms=N    waits N ms on a timer, then 200 { waited: N }; with
//                      `say=<text>`, first prints `waiting <text>`, so that a
//                      test knows the request is given to the code
//   GET  /oom          `new Array(2**27).fill(0)`: the engine ends its process
//                      when its heap is full (one allocation in one piece)
//   GET  /heap-small   fills the heap in small pieces: ended at its limit
//   GET  /cpu          a loop that never yields: ended at the CPU limit
//   GET  /never        never answers: ended at the time limit
//   GET  /stack        recursion without end
//   GET  /wasm         makes and touches `WebAssembly.Memory` (64 MiB each) for
//                      ever: only the engine process's memory limit ends it
//   POST /calls        { calls: [{ operation, arguments }], pauseMs, holdMs }:
//                      each call awaited in turn (a pause between), then the
//                      request is held holdMs more, so that it is in flight;
//                      200 { answers }

// The marker: a text of the Application's own, kept in a global so that it is
// in the memory of whatever runs this code.
const ENGINE_MARKER = "vm-engine-marker-6e1d0b52a9c47f38";
globalThis.engineMarker = ENGINE_MARKER;

const json = (value, status = 200) =>
  new Response(JSON.stringify(value), {
    status,
    headers: { "content-type": "application/json" },
  });

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

const message = (e) => String((e && e.message) || e);

const MIB = 1024 * 1024;

globalThis.default = {
  async fetch(request) {
    const url = new URL(request.url);
    const path = url.pathname;

    if (path === "/plain") return json({ plain: true, held: globalThis.engineMarker.length });

    if (path === "/wait") {
      const ms = Number(url.searchParams.get("ms") || 0);
      const say = url.searchParams.get("say");
      if (say) console.log(`waiting ${say}`);
      await sleep(ms);
      return json({ waited: ms });
    }

    if (path === "/oom") {
      return json({ length: new Array(2 ** 27).fill(0).length });
    }

    if (path === "/heap-small") {
      const a = [];
      for (;;) a.push({ x: a.length });
    }

    if (path === "/cpu") {
      for (;;);
    }

    if (path === "/never") {
      return new Promise(() => {});
    }

    if (path === "/stack") {
      const f = () => f() + 1;
      return json({ depth: f() });
    }

    if (path === "/wasm") {
      // Fast enough to reach the engine process's limit (2 GiB) well inside
      // the request's CPU limit of 2 s: a memory is reserved, not committed,
      // so one write in every 4,096 bytes (a page) is all it takes to make the
      // kernel give the page; 2 GiB is 524,288 writes and 524,288 page
      // faults, a fraction of a second, where `fill` would write every byte.
      const held = [];
      for (;;) {
        const memory = new WebAssembly.Memory({ initial: 1024 }); // 64 MiB
        const view = new Uint8Array(memory.buffer);
        for (let i = 0; i < view.length; i += 4096) view[i] = 1;
        held.push(memory);
      }
    }

    if (path === "/calls" && request.method === "POST") {
      const body = await request.json();
      const pause = Number(body.pauseMs || 0);
      const hold = Number(body.holdMs || 0);
      const answers = [];
      for (const c of body.calls || []) {
        try {
          answers.push(await env.VM.invoke(c.operation, c.arguments));
        } catch (e) {
          answers.push({ threw: message(e) });
        }
        if (pause) await sleep(pause);
      }
      if (hold) await sleep(hold);
      return json({ answers: answers.map((a) => (a && a.ok ? { ok: true } : a)), held: ENGINE_MARKER.length / MIB });
    }

    return new Response("no such path " + path, { status: 404 });
  },
};
