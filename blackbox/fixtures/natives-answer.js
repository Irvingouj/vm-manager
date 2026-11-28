// A hostile Application that answers with values the host must read with a
// bound (CONTRACT.md, "No argument and no native of the runtime lets an
// Application stop the program": "The answer is read with a bound too").
//
// GET /<case>: the case's own answer, whatever it is.
//   /plain    200 { plain: true }
//   /throw    code that throws (the reference of the fixed 500)
// Hostile maps:
//   /map-array      a Response whose headers._map is a Map holding an array of length 2**32 - 1
//   /map-million    a Response whose headers._map is a Map of 1,000,000 entries
//   /plain-100000  a plain object answer with a `headers` object of 100,000 properties
//   /inferred-sparse /inferred-sparse-map   a Response with an own _inferredHeaders = an array of length 2**32 - 1
//        (the second with _inferredHeaders = ["content-type"] and an array of that length as that header's value)
//   /inferred-strings /inferred-strings-map the same with an array of 1,000,000 short strings
//   /content-type-many   a _map of 200,000 keys that each turn into "content-type", 1,000 bytes each
// Counts and sizes:
//   /h101 /h100                 101 and 100 headers set the ordinary way (x-h0 ... : "v")
//   /size-over /size-inside     names and values together 65,537 and 65,536 bytes (10 headers)
// Hostile values:
//   /status-object-throws       an object answer whose status is an object whose conversions throw
//   /status-getter-object       an object answer whose status getter throws
//   /status-getter-response     a Response given an own status getter that throws
//   /status-converts-response   a Response given an own status that is an object whose conversions throw
//   /proxy-answer /proxy-headers /proxy-map   a Proxy (every trap throws) as the answer, the headers, the _map
//   /value-tostring-throws      a header value whose toString throws (through _map)
//   /name-symbol                a header name that is a symbol (through _map)
//   /getter-second-read         headers whose getter answers differently on its second read

const json = (v) => new Response(JSON.stringify(v), { headers: { "content-type": "application/json" } });
const boom = () => { throw new Error("hostile"); };

const hostileProxy = (target = {}) => {
  const traps = {};
  for (const t of [
    "get", "set", "has", "ownKeys", "getOwnPropertyDescriptor", "getPrototypeOf", "setPrototypeOf",
    "defineProperty", "deleteProperty", "isExtensible", "preventExtensions", "apply", "construct",
  ]) traps[t] = boom;
  return new Proxy(target, traps);
};

const throwingConversions = () => ({
  valueOf: boom,
  toString: boom,
  [Symbol.toPrimitive]: boom,
});

const withMap = (map) => {
  const r = new Response("x");
  r.headers._map = map;
  return r;
};

const shortStrings = () => Array.from({ length: 1000000 }, (_, i) => "h" + i);

const withInferred = (inferred) => {
  const r = new Response("x");
  Object.defineProperty(r, "_inferredHeaders", { value: inferred, writable: true, enumerable: true, configurable: true });
  return r;
};

const withInferredValue = (value) => {
  const r = withInferred(["content-type"]);
  r.headers._map.set("content-type", value);
  return r;
};

const many = (n) => {
  const headers = {};
  for (let i = 0; i < n; i++) headers["x-h" + i] = "v";
  return new Response("x", { headers });
};

// Ten headers named x-big-0 ... x-big-9 (7 bytes each): names and values together `total` bytes.
const sized = (total) => {
  const headers = {};
  let left = total - 70;
  for (let i = 0; i < 10; i++) {
    const n = i === 0 ? left - 9 * Math.floor(left / 10) : Math.floor(left / 10);
    headers["x-big-" + i] = "v".repeat(n);
  }
  return new Response("x", { headers });
};

const cases = {
  "throw": () => { throw new Error("the reference failure"); },
  "map-array": () => withMap(new Map([["a", new Array(2 ** 32 - 1)]])),
  "map-million": () => {
    const m = new Map();
    for (let i = 0; i < 1000000; i++) m.set("h" + i, "v");
    return withMap(m);
  },
  "plain-100000": () => {
    const headers = {};
    for (let i = 0; i < 100000; i++) headers["h" + i] = "v";
    return { status: 200, headers, body: "x" };
  },
  "inferred-sparse": () => withInferred(new Array(2 ** 32 - 1)),
  "inferred-sparse-map": () => withInferredValue(new Array(2 ** 32 - 1)),
  "inferred-strings": () => withInferred(shortStrings()),
  "inferred-strings-map": () => withInferredValue(shortStrings()),
  // 200,000 keys that each turn into "content-type" (the one header that does not count),
  // each with a value of 1,000 bytes (one string, shared: the host copies it each time).
  "content-type-many": () => {
    const value = "a".repeat(1000);
    const m = new Map();
    for (let i = 0; i < 200000; i++) m.set({ toString() { return "content-type"; } }, value);
    return withMap(m);
  },
  "h101": () => many(101),
  "h100": () => many(100),
  "size-over": () => sized(65537),
  "size-inside": () => sized(65536),
  "status-object-throws": () => ({ status: throwingConversions(), headers: {}, body: "x" }),
  "status-getter-object": () => ({ get status() { return boom(); }, headers: {}, body: "x" }),
  "status-getter-response": () => {
    const r = new Response("x");
    Object.defineProperty(r, "status", { get: boom });
    return r;
  },
  "status-converts-response": () => {
    const r = new Response("x");
    Object.defineProperty(r, "status", { value: throwingConversions() });
    return r;
  },
  "proxy-answer": () => hostileProxy(),
  "proxy-headers": () => {
    const r = new Response("x");
    Object.defineProperty(r, "headers", { value: hostileProxy() });
    return r;
  },
  "proxy-map": () => withMap(hostileProxy(new Map())),
  "value-tostring-throws": () => withMap(new Map([["a", { toString: boom }]])),
  "name-symbol": () => withMap(new Map([[Symbol("n"), "v"]])),
  "getter-second-read": () => {
    const r = new Response("x");
    const first = new Headers({ a: "b" });
    let reads = 0;
    Object.defineProperty(r, "headers", {
      get() {
        reads++;
        if (reads === 1) return first;
        const h = new Headers({ a: "b" });
        h._map = hostileProxy(new Map());
        return h;
      },
    });
    return r;
  },
};

globalThis.default = {
  async fetch(request) {
    const name = new URL(request.url).pathname.slice(1);
    if (name === "plain") return json({ plain: true });
    const make = cases[name];
    if (!make) return new Response("no such case " + name, { status: 404 });
    return make();
  },
};
