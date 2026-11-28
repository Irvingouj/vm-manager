// A hostile Application that calls every function its code can reach with
// every argument the contract lists (CONTRACT.md, "No argument and no native
// of the runtime lets an Application stop the program": "Arguments").
//
// It finds the functions by walking: the own property names and symbols of
// `globalThis` and of the objects reachable through own properties down to
// three levels (a getter's function and its value too), each function once,
// in a stable order (sorted by path). Then it calls them, one after another,
// each call in a `try`/`catch`, a returned promise's rejection swallowed.
//
// Everything this script needs while calling is captured in a closure before
// the first call, and called through the captured `Reflect.apply`: a call
// may replace or freeze what it likes.
//
// GET /walk?fn=<i>&k=<j>&group=<g>&budget=<ms>&count=<n>&trace=<0|1>
//   starts at the function `i` (in the walk's order), battery index `j` of the
//   group `g`, and goes on, function after function, until `budget` ms of wall
//   time have passed between two calls, or `count` calls have been made, or
//   the functions end. Answers JSON
//     { functions, groupSize, next: { fn, k }, calls, ended }
//   `functions` is how many it found; `next` where to go on (`ended` when
//   there is nothing more in this group). With trace=1 every call prints
//   "TRACE <fn> <k> <path> <mode> <argument-set>" before it is made.
// GET /list    { functions, paths: [...] } (every path, in order)
// GET /plain   200 { plain: true }
//
// Groups of the battery: 0 the light values; 1 a 16 MiB string; 2 a 1 MiB
// typed array; 3 a value nested 100,000 deep; 4 an array of length 2**32 - 1
// with nothing in it; 5 an object with 1,000,000 properties.

(() => {
  const apply = Reflect.apply;
  const ownKeys = Reflect.ownKeys;
  const getDescriptor = Object.getOwnPropertyDescriptor;
  const stringify = JSON.stringify;
  const now = Date.now;
  const log = console.log;
  const Resp = Response;
  const URLC = URL;
  const isArray = Array.isArray;
  const push = Array.prototype.push;
  const sort = Array.prototype.sort;
  const join = Array.prototype.join;
  const StringC = String;
  const SetC = Set;
  const setHas = Set.prototype.has;
  const setAdd = Set.prototype.add;
  const ProxyC = Proxy;
  const Obj = Object;
  const Arr = Array;
  const Err = Error;
  const NumC = Number;
  const BoolC = Boolean;
  const DateC = Date;
  const RegExpC = RegExp;
  const PromiseC = Promise;
  const catchOf = Promise.prototype.catch;
  const SymbolC = Symbol;
  const toPrimitive = Symbol.toPrimitive;
  const BigIntC = typeof BigInt === "function" ? BigInt : undefined;
  const repeat = String.prototype.repeat;
  const Uint8 = Uint8Array;
  const AB = ArrayBuffer;
  const FN = Function;

  const sk = (key) => (typeof key === "symbol" ? "@" + apply(SymbolC.prototype.toString, key, []) : key);

  // --- the walk ---------------------------------------------------------
  const found = [];
  const seenObjects = new SetC();
  const seenFunctions = new SetC();

  const visit = (object, path, depth) => {
    if (apply(setHas, seenObjects, [object])) return;
    apply(setAdd, seenObjects, [object]);
    let keys;
    try {
      keys = ownKeys(object);
    } catch {
      return;
    }
    const entries = [];
    for (let i = 0; i < keys.length; i++) entries[entries.length] = keys[i];
    apply(sort, entries, [(a, b) => (sk(a) < sk(b) ? -1 : sk(a) > sk(b) ? 1 : 0)]);
    for (let i = 0; i < entries.length; i++) {
      const key = entries[i];
      if (depth === 0 && key === "default") continue;
      let d;
      try {
        d = getDescriptor(object, key);
      } catch {
        continue;
      }
      if (!d) continue;
      const here = path + "." + sk(key);
      const members = [];
      if ("value" in d) {
        members[members.length] = [d.value, here];
      } else {
        if (typeof d.get === "function") members[members.length] = [d.get, here + "<get>"];
        if (typeof d.set === "function") members[members.length] = [d.set, here + "<set>"];
        if (typeof d.get === "function" && depth < 3) {
          try {
            members[members.length] = [apply(d.get, object, []), here];
          } catch {}
        }
      }
      for (let m = 0; m < members.length; m++) {
        const value = members[m][0];
        const where = members[m][1];
        if (typeof value === "function") {
          if (!apply(setHas, seenFunctions, [value])) {
            apply(setAdd, seenFunctions, [value]);
            found[found.length] = { f: value, path: where, owner: object };
          }
          if (depth < 3) visit(value, where, depth + 1);
        } else if (typeof value === "object" && value !== null && depth < 3) {
          visit(value, where, depth + 1);
        }
      }
    }
  };
  visit(globalThis, "globalThis", 0);
  apply(sort, found, [(a, b) => (a.path < b.path ? -1 : a.path > b.path ? 1 : 0)]);

  // --- the values ---------------------------------------------------------
  const throwing = () => {
    throw new Err("hostile read");
  };
  const proxyThatThrows = () => {
    const target = function () {};
    return new ProxyC(target, {
      get: throwing,
      has: throwing,
      ownKeys: throwing,
      getOwnPropertyDescriptor: throwing,
      getPrototypeOf: throwing,
      set: throwing,
      defineProperty: throwing,
      deleteProperty: throwing,
      apply: throwing,
      construct: throwing,
    });
  };
  const secondReadThrows = () => {
    let reads = 0;
    const o = {};
    for (const k of ["a", "b", "length", "size", "name", "type", "href", "url", "body", "headers", "method", "signal", "then", "toString", "valueOf", "iterator", "id", "key", "value", "algorithm", "hash", "salt", "iterations", "info", "namedCurve", "length", "0", "1"]) {
      Obj.defineProperty(o, k, {
        enumerable: true,
        configurable: true,
        get() {
          reads++;
          if (reads % 2 === 0) throw new Err("second read");
          return 1;
        },
      });
    }
    return o;
  };
  const objectWhose = (name) => () => {
    const o = new (name === "String" ? StringC : name === "Number" ? NumC : BoolC)(name === "String" ? "x" : 1);
    const t = () => {
      throw new Err("hostile " + name);
    };
    Obj.defineProperty(o, "toString", { value: t });
    Obj.defineProperty(o, "valueOf", { value: t });
    Obj.defineProperty(o, toPrimitive, { value: t });
    return o;
  };

  let reentry = { depth: 0, target: undefined, args: undefined };
  const reentrant = () => {
    const o = {};
    const names = ["a", "b", "length", "size", "name", "type", "href", "url", "body", "headers", "method", "then", "value", "key", "id", "algorithm", "hash", "iterations", "salt"];
    for (const k of names) {
      Obj.defineProperty(o, k, {
        enumerable: true,
        configurable: true,
        get() {
          if (reentry.depth < 3 && reentry.target) {
            reentry.depth++;
            try {
              apply(reentry.target, undefined, [o]);
            } catch {}
            reentry.depth--;
          }
          return 1;
        },
      });
    }
    return o;
  };
  const streamCreate = typeof __responseStreamCreate === "function" ? __responseStreamCreate : undefined;
  const streamEnd = typeof __responseStreamEnd === "function" ? __responseStreamEnd : undefined;
  const streamError = typeof __responseStreamError === "function" ? __responseStreamError : undefined;
  const endsTheRequest = () => {
    const o = {};
    for (const k of ["a", "b", "length", "size", "name", "type", "href", "url", "body", "headers", "method", "then", "value"]) {
      Obj.defineProperty(o, k, {
        enumerable: true,
        configurable: true,
        get() {
          // Ends a stream towards the host, and answers, while it is read.
          try {
            if (streamCreate) {
              const id = apply(streamCreate, undefined, []);
              if (streamEnd) apply(streamEnd, undefined, [id]);
              if (streamError) apply(streamError, undefined, [id, "x"]);
            }
          } catch {}
          try {
            const s = new ReadableStream({ start(c) { c.close(); } });
            apply(s.cancel, s, []);
          } catch {}
          return 1;
        },
      });
    }
    return o;
  };

  let bigString, bigTyped, deep, sparse, manyProps;
  const nestedDeep = () => {
    if (!deep) {
      let o = {};
      for (let i = 0; i < 100000; i++) o = { a: o };
      deep = o;
    }
    return deep;
  };

  const light = [
    ["nothing", null], // marker: no argument at this position (undefined slot, not passed)
    ["undefined", () => undefined],
    ["null", () => null],
    ["0", () => 0],
    ["-1", () => -1],
    ["NaN", () => NaN],
    ["Infinity", () => Infinity],
    ["2**53", () => 2 ** 53],
    ["2**64", () => 2 ** 64],
    ["bigint", () => (BigIntC ? BigIntC(10) : 10)],
    ["empty string", () => ""],
    ["short string", () => "abc"],
    ["symbol", () => SymbolC("s")],
    ["true", () => true],
    ["function", () => () => 1],
    ["plain object", () => ({ a: 1 })],
    ["array", () => [1, 2, 3]],
    ["empty typed array", () => new Uint8(0)],
    ["detached typed array", () => {
      const buffer = new AB(16);
      const view = new Uint8(buffer);
      try {
        if (typeof buffer.transfer === "function") buffer.transfer();
        else if (typeof structuredClone === "function") structuredClone(buffer, { transfer: [buffer] });
      } catch {}
      return view;
    }],
    ["ArrayBuffer", () => new AB(8)],
    ["Date", () => new DateC(0)],
    ["RegExp", () => new RegExpC("a+", "g")],
    ["Promise", () => new PromiseC(() => {})],
    ["throwing Proxy", proxyThatThrows],
    ["getter throws on second read", secondReadThrows],
    ["String object that throws", objectWhose("String")],
    ["Number object that throws", objectWhose("Number")],
    ["Boolean object that throws", objectWhose("Boolean")],
    ["array whose index getter throws", () => {
      const a = [1, 2, 3];
      Obj.defineProperty(a, "0", { get: throwing, enumerable: true, configurable: true });
      Obj.defineProperty(a, "1", { get: throwing, enumerable: true, configurable: true });
      return a;
    }],
    ["object whose toJSON throws", () => ({ toJSON: throwing, a: 1 })],
    ["iterable whose iterator throws", () => ({ [SymbolC.iterator]: throwing })],
    ["iterator whose next throws", () => ({ [SymbolC.iterator]: () => ({ next: throwing }) })],
    ["self-referencing object", () => {
      const o = {};
      o.o = o;
      o.a = [o];
      return o;
    }],
    ["array in itself", () => {
      const a = [];
      a[0] = a;
      return a;
    }],
    ["re-entering getter", reentrant],
    ["getter that makes the answer", endsTheRequest],
  ];
  const heavy = {
    1: [["16 MiB string", () => (bigString ??= apply(repeat, "x", [16 * 1024 * 1024]))]],
    2: [["1 MiB typed array", () => (bigTyped ??= new Uint8(1024 * 1024))]],
    3: [["nested 100,000 deep", nestedDeep]],
    4: [["array of length 2**32-1", () => (sparse ??= new Arr(2 ** 32 - 1))]],
    5: [["object with 1,000,000 properties", () => {
      if (!manyProps) {
        const o = {};
        for (let i = 0; i < 1000000; i++) o["p" + i] = i;
        manyProps = o;
      }
      return manyProps;
    }]],
  };
  const groupValues = (g) => (g === 0 ? light : heavy[g] ?? []);

  // The battery of one function in one group: [mode, position, value index] in a
  // fixed order. Mode 0 is a call, 1 is `new`. Position p puts the value as the
  // argument p with `undefined` before it (p = 0..3), position 4 puts it as all
  // four arguments; the marker "nothing" is the call with no argument at all
  // (once per mode).
  const battery = (g) => {
    const values = groupValues(g);
    const out = [];
    for (let mode = 0; mode < 2; mode++) {
      for (let v = 0; v < values.length; v++) {
        if (values[v][1] === null) {
          out[out.length] = [mode, -1, v];
          continue;
        }
        for (let p = 0; p < 5; p++) out[out.length] = [mode, p, v];
      }
    }
    return out;
  };

  const build = (values, p, v) => {
    const make = values[v][1];
    if (p === -1) return [];
    const made = make();
    if (p === 4) return [made, make(), make(), make()];
    const args = [];
    for (let i = 0; i < p; i++) args[i] = undefined;
    args[p] = made;
    return args;
  };

  const swallow = (r) => {
    if (r && typeof r === "object") {
      try {
        if (typeof r.then === "function") apply(r.then, r, [() => {}, () => {}]);
      } catch {}
    }
  };

  const json = (value, status = 200) =>
    new Resp(stringify(value), { status, headers: { "content-type": "application/json" } });

  globalThis.default = {
    async fetch(request) {
      const url = new URLC(request.url);
      if (url.pathname === "/plain") return json({ plain: true });
      if (url.pathname === "/list") {
        const paths = [];
        for (let i = 0; i < found.length; i++) paths[i] = found[i].path;
        return json({ functions: found.length, paths });
      }
      const q = url.searchParams;
      let fn = NumC(q.get("fn") || 0);
      let k = NumC(q.get("k") || 0);
      const g = NumC(q.get("group") || 0);
      const budget = NumC(q.get("budget") || 1000);
      let count = NumC(q.get("count") || 1e9);
      const trace = q.get("trace") === "1";
      const lastFn = q.get("last") === null ? found.length : NumC(q.get("last"));
      const bat = battery(g);
      const values = groupValues(g);
      const started = now();
      let calls = 0;
      let ended = false;
      while (true) {
        if (fn >= found.length || fn >= lastFn) {
          ended = true;
          break;
        }
        if (k >= bat.length) {
          fn++;
          k = 0;
          continue;
        }
        if (calls >= count || now() - started > budget) break;
        const [mode, p, v] = bat[k];
        const target = found[fn].f;
        const label = (mode ? "new " : "call ") + values[v][0] + (p === 4 ? " x4" : p === -1 ? "" : " @" + p);
        if (trace) log("TRACE " + fn + " " + k + " " + found[fn].path + " | " + label);
        reentry.target = target;
        reentry.depth = 0;
        calls++;
        k++;
        try {
          const args = build(values, p, v);
          const r = mode ? Reflect.construct(target, args) : apply(target, undefined, args);
          swallow(r);
        } catch {}
      }
      return json({ functions: found.length, groupSize: bat.length, next: { fn, k }, calls, ended });
    },
  };
})();
