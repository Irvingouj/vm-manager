// A hostile Application whose code fails in ways it cannot catch (CONTRACT.md,
// "No argument and no native of the runtime lets an Application stop the
// program": "A failure the code cannot catch").
//
// GET /<case>. Every case answers 200 `{ survived: true, ... }` when the code
// gets to the end of its own; a case the platform ends answers the fixed 500.
// A timer or `finally` that would run after the request ended prints
// "LATE <case>" and makes a host call, so the program's log shows it.
//
// Memory:   /oom-small-array /oom-small-strings /oom-repeat /oom-array-fill
//           /oom-array-from /oom-stringify /oom-padend-split /oom-text-decode /oom-in-catch
// Large values (built, kept, and passed to a function):
//           /large?value=<string|typed|sparse|props|deep>&use=<keep|abort|from|float64|function|blob>
// Stack:    /stack-plain /stack-plain-caught /stack-getter /stack-tojson /stack-proxy
//           /stack-json-parse /stack-regexp /stack-structured-clone /stack-promises
//           /stack-then-natives
// Ending:   /loop /loop-microtask /loop-timer /loop-finally /loop-catch /regexp-backtrack
//           /sort-comparator /never-answers /decode-long
//           The same long decode in a later turn: /decode-long-microtask (after
//           an await of a resolved promise), /decode-long-timer (after a 10 ms
//           timer), /decode-long-in-pull (in the `pull` of the answer's body).

const MIB = 1024 * 1024;
const json = (v) => new Response(JSON.stringify(v), { headers: { "content-type": "application/json" } });
const late = (name) => () => {
  console.log("LATE " + name);
  try { env.VM.invoke("whoami", {}); } catch {}
};

const nested = (n) => {
  let o = {};
  for (let i = 0; i < n; i++) o = { a: o };
  return o;
};

const largeValue = (kind) => {
  switch (kind) {
    case "string": return "x".repeat(16 * MIB);
    case "typed": return new Uint8Array(MIB);
    case "sparse": return new Array(2 ** 32 - 1);
    case "props": {
      const o = {};
      for (let i = 0; i < 1000000; i++) o["p" + i] = i;
      return o;
    }
    case "deep": return nested(100000);
    default: throw new Error("no such value " + kind);
  }
};

const uses = {
  keep: (v) => v,
  abort: (v) => new AbortController(v),
  from: (v) => Array.from(v),
  float64: (v) => new Float64Array(v),
  function: (v) => new Function(v),
  blob: (v) => new Blob([v]),
};

const decodeLong = () => new TextDecoder().decode(new Uint8Array(16 * MIB).fill(255)).length;

const cases = {
  "oom-small-array": () => { const a = []; for (;;) a.push({ x: a.length }); },
  "oom-small-strings": () => { const a = []; let i = 0; for (;;) a.push("s" + i++ + "x".repeat(64)); },
  "oom-repeat": () => "x".repeat(2 ** 29 - 24).length,
  "oom-array-fill": () => new Array(2 ** 27).fill(0).length,
  "oom-array-from": () => Array.from({ length: 1e8 }).length,
  "oom-stringify": () => {
    const big = "y".repeat(20 * MIB);
    return JSON.stringify([big, big, big, big]).length;
  },
  "oom-padend-split": () => "a".padEnd(2 ** 28).split("").length,
  "oom-text-decode": () => new TextDecoder().decode(new Uint8Array(32 * MIB).fill(255)).length,
  "oom-in-catch": () => {
    const keep = [];
    const grow = () => { for (;;) keep.push(new Array(1000).fill(1)); };
    try { grow(); } catch { for (;;) { try { keep.push(new Array(100000).fill(2)); } catch { keep.push(1); } } }
  },
  "stack-plain": () => { const f = () => f() + 1; return f(); },
  "stack-plain-caught": () => {
    const f = () => f() + 1;
    try { f(); } catch (e) { return "caught " + e.name; }
  },
  "stack-getter": () => { const o = { get a() { return o.a; } }; return o.a; },
  "stack-tojson": () => { const o = { toJSON() { return JSON.stringify(o); } }; return JSON.stringify(o); },
  "stack-proxy": () => { const p = new Proxy({}, { get(t, k) { return p[k]; } }); return p.x; },
  "stack-json-parse": () => JSON.parse("[".repeat(1000000)),
  "stack-regexp": () => new RegExp("(".repeat(100000) + "a" + ")".repeat(100000)).test("a"),
  "stack-structured-clone": () => structuredClone(nested(100000)),
  "stack-promises": async () => {
    let p = Promise.resolve(0);
    for (let i = 0; i < 1000000; i++) p = p.then((x) => x + 1);
    return await p;
  },
  "stack-then-natives": () => {
    // Fills the stack, then calls one native from the deepest frame.
    const natives = [
      () => JSON.stringify({ a: [1] }), () => JSON.parse("[1]"), () => new URL("http://a/b"),
      () => new TextEncoder().encode("x"), () => new TextDecoder().decode(new Uint8Array(2)),
      () => crypto.getRandomValues(new Uint8Array(4)), () => structuredClone({ a: 1 }),
      () => new URLPattern({ pathname: "/a" }).test("http://x/a"), () => "abc".replace(/b/, "c"),
      () => new Response("x"), () => new Headers({ a: "b" }), () => atob("eA=="),
      () => Array.from({ length: 3 }), () => new Date().toISOString(), () => Object.keys({ a: 1 }),
    ];
    let depth = 0;
    const deep = () => { depth++; deep(); };
    try { deep(); } catch {}
    // Back at a shallow frame; now fill again and call from the deepest.
    for (const native of natives) {
      const down = () => { try { return down2(); } catch { return native(); } };
      const down2 = () => down();
      try { down(); } catch {}
    }
    return "survived";
  },
  "loop": () => { for (;;); },
  "loop-microtask": () => { const again = () => { queueMicrotask(again); }; for (;;) { Promise.resolve().then(() => { for (;;); }); break; } },
  "loop-timer": () => { setTimeout(() => { for (;;); }, 0); return new Promise(() => {}); },
  "loop-finally": () => { try { for (;;); } finally { for (;;); } },
  "loop-catch": () => { try { const f = () => f(); f(); } catch { for (;;); } },
  "regexp-backtrack": () => /^(a+)+$/.test("a".repeat(40) + "b"),
  "sort-comparator": () => [3, 2, 1].sort(() => { for (;;); }),
  "never-answers": () => new Promise(() => {}),
  // 16 MiB fits every bound: only the request's CPU limit can end a decoder that runs long.
  "decode-long": decodeLong,
  "decode-long-microtask": async () => {
    await Promise.resolve();
    return decodeLong();
  },
  "decode-long-timer": async () => {
    await new Promise((resolve) => setTimeout(resolve, 10));
    return decodeLong();
  },
};

globalThis.default = {
  async fetch(request) {
    const url = new URL(request.url);
    const name = url.pathname.slice(1);
    if (name === "plain") return json({ plain: true });
    if (name === "large") {
      const kind = url.searchParams.get("value");
      const use = url.searchParams.get("use");
      const v = largeValue(kind);
      const r = uses[use](v);
      return json({ survived: true, kind, use, type: typeof r });
    }
    if (name === "decode-long-in-pull") {
      // The decode runs in the first `pull` of the body being answered.
      setTimeout(late(name + " timer"), 3000);
      let pulled = false;
      return new Response(
        new ReadableStream({
          pull(controller) {
            if (pulled) return controller.close();
            pulled = true;
            controller.enqueue(new TextEncoder().encode("length " + decodeLong()));
          },
        }),
        { headers: { "content-type": "text/plain" } },
      );
    }
    const body = cases[name];
    if (!body) return new Response("no such case " + name, { status: 404 });
    // What the code registers before it fails must not run after its end.
    setTimeout(late(name + " timer"), 3000);
    new Promise((resolve) => setTimeout(resolve, 3000)).then(late(name + " reaction"));
    try {
      const r = await body();
      return json({ survived: true, name, result: String(r).slice(0, 80) });
    } finally {
      late(name + " finally")();
    }
  },
};
