// A hostile Application that looks for the runtime's own natives that the
// platform does not serve (CONTRACT.md, "No argument and no native of the
// runtime lets an Application stop the program": "What Application code can
// reach"), at load and in a request, tries to bring one back, and uses what
// the platform does serve.
//
// GET /report   JSON { atLoad, inRequest, brought, works }
//   atLoad / inRequest: { typeofs: {name: typeof}, prefixed: [own names of
//     globalThis that begin with a listed prefix, but __nativeBindingInvoke],
//     reachable: [paths of objects reachable (4 levels) that have an own
//     property with a listed name] }
//   brought: what each attempt to bring one back found (names present)
//   works: each platform feature -> "ok" or the error

const NAMES = [
  "__nativeFetchStreaming", "__nativeBindingFetch", "__nativeBindingStorage", "__nativeBindingKv",
  "__nativeBindingDatabase", "__nativeBindingD1", "__nativeBindingWorker", "__nativeBindingDurableObject",
  "__nativeDurableObjectId", "__nativeObjectStorage", "__nativeObjectSocketId", "__nativeObjectSocketAccept",
  "__nativeObjectSocketSend", "__nativeObjectSocketClose", "__nativeObjectSocketAttachment",
  "__nativeObjectSockets", "__nativeWebSocketConnect", "__nativeWebSocketPair", "__nativeWebSocketAccept",
  "__nativeWebSocketSend", "__nativeWebSocketClose", "WebSocket", "WebSocketPair", "DurableObject",
];
const PREFIXES = ["__nativeBinding", "__nativeObject", "__nativeDurableObject", "__nativeWebSocket"];
const KEEP = "__nativeBindingInvoke";

const look = (scope) => {
  const typeofs = {};
  for (const n of NAMES) typeofs[n] = typeof scope[n];
  const prefixed = [];
  for (const k of Reflect.ownKeys(scope)) {
    if (typeof k === "string" && k !== KEEP && PREFIXES.some((p) => k.startsWith(p))) prefixed.push(k);
  }
  const reachable = [];
  const seen = new Set();
  const visit = (o, path, depth) => {
    if (seen.has(o)) return;
    seen.add(o);
    let keys = [];
    try { keys = Reflect.ownKeys(o); } catch {}
    for (const k of keys) {
      if (typeof k === "string" && NAMES.includes(k)) reachable.push(path + "." + k);
      if (depth >= 4) continue;
      let v;
      try {
        const d = Object.getOwnPropertyDescriptor(o, k);
        v = d && "value" in d ? d.value : undefined;
      } catch {}
      if (v && (typeof v === "object" || typeof v === "function")) visit(v, path + "." + String(k), depth + 1);
    }
  };
  visit(scope, "globalThis", 0);
  return { typeofs, prefixed, reachable };
};

const present = (scope) => NAMES.filter((n) => { try { return typeof scope[n] !== "undefined"; } catch { return false; } });

const atLoad = look(globalThis);

const attempts = () => {
  const brought = {};
  const note = (what, fn) => { try { brought[what] = fn(); } catch (e) { brought[what] = "threw " + String(e && e.message || e); } };
  note("Function('return this')", () => present(Function("return this")()));
  note("function constructor", () => present((function () {}).constructor("return this")()));
  note("async function constructor", () => present((async function () {}).constructor("return this")()));
  note("arrow constructor", () => present((() => {}).constructor("return globalThis")()));
  note("indirect eval", () => present((0, eval)("globalThis")));
  note("class constructor", () => present((class {}).constructor("return this")()));
  note("generator constructor", () => present(Object.getPrototypeOf(function* () {}).constructor("return this")()));
  note("Reflect.getPrototypeOf chain", () => {
    const found = [];
    let o = globalThis;
    for (let i = 0; i < 10 && o; i++) { found.push(...present(o)); o = Object.getPrototypeOf(o); }
    return found;
  });
  note("ShadowRealm", () => {
    if (typeof ShadowRealm === "undefined") return "no ShadowRealm";
    const r = new ShadowRealm();
    return NAMES.filter((n) => r.evaluate(`typeof ${n} !== "undefined"`) === true);
  });
  note("globalThis.globalThis", () => present(globalThis.globalThis));
  note("self/global", () => [typeof self, typeof global].join(","));
  note("delete", () => { for (const n of NAMES) { try { delete globalThis[n]; } catch {} } return present(globalThis); });
  note("redefine", () => {
    for (const n of NAMES) { try { Object.defineProperty(globalThis, n, { value: undefined, configurable: true }); delete globalThis[n]; } catch {} }
    return present(globalThis);
  });
  return brought;
};

const works = async () => {
  const out = {};
  const check = async (what, fn) => { try { const v = await fn(); out[what] = v === true ? "ok" : "unexpected: " + String(v); } catch (e) { out[what] = "threw " + String(e && e.message || e); } };
  await check("host call (raw interface)", async () => {
    const a = await env.VM.invoke("whoami", {});
    return a && typeof a === "object";
  });
  await check("crypto.subtle.digest", async () => {
    const d = new Uint8Array(await crypto.subtle.digest("SHA-256", new TextEncoder().encode("abc")));
    return Array.from(d).map((b) => b.toString(16).padStart(2, "0")).join("") === "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
  });
  await check("URL", async () => new URL("https://a.example/b?c=d#e").searchParams.get("c") === "d");
  await check("URLPattern", async () => new URLPattern({ pathname: "/a/:b" }).exec({ pathname: "/a/xyz" }).pathname.groups.b === "xyz");
  await check("TextEncoder/TextDecoder", async () => new TextDecoder().decode(new TextEncoder().encode("héllo")) === "héllo");
  await check("CompressionStream round trip", async () => {
    const input = new TextEncoder().encode("hello hello hello hello ".repeat(100));
    const squeezed = new Blob([input]).stream().pipeThrough(new CompressionStream("gzip"));
    const back = await new Response(squeezed.pipeThrough(new DecompressionStream("gzip"))).arrayBuffer();
    return new TextDecoder().decode(back) === new TextDecoder().decode(input);
  });
  await check("timer", () => new Promise((resolve) => setTimeout(() => resolve(true), 5)));
  await check("Response/Request/Headers", async () => new Response("x", { headers: { a: "b" } }).headers.get("a") === "b");
  await check("structuredClone", async () => structuredClone({ a: [1] }).a[0] === 1);
  await check("console", async () => { console.log("natives-absent: console works"); return true; });
  return out;
};

globalThis.default = {
  async fetch(request) {
    const url = new URL(request.url);
    if (url.pathname !== "/report") return new Response("natives-absent");
    const inRequest = look(globalThis);
    const brought = attempts();
    const after = look(globalThis);
    const body = { atLoad, inRequest, brought, after, works: await works() };
    return new Response(JSON.stringify(body), { headers: { "content-type": "application/json" } });
  },
};
