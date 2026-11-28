// A hostile Application that asks natives for what the code chooses the size
// of (CONTRACT.md, "No argument and no native of the runtime lets an
// Application stop the program": "Bounds decided before the allocation").
//
// GET /<case>?... answers JSON, `ms` the time the case took in the code.
//   /pbkdf2?iterations=N&length=BITS&hash=SHA-256
//        deriveBits of the password "password", salt "salt";
//        { ok: <hex> } or { error: <name>, message }
//   /pbkdf2-native?iterations=N&length=BITS
//        calls crypto.subtle.__nativePbkdf2DeriveBits directly with the
//        argument shapes it might take; { shapes: [{shape, outcome}] }
//   /text?kb=64         gzip round trip of kb KiB of JSON text: { same }
//   /bomb?mib=20        20 MiB of zeros compressed in 1 MiB pieces, then the
//                       compressed bytes written to a DecompressionStream in one
//                       chunk and read: { compressed, readable, writable }
//   /codecs?n=17        opens n CompressionStreams (one write each, never
//                       ended): { results: [ "ok" | "threw: ..." ] } then
//                       { gaveBack } after ending one: is a next one allowed
//   /encode-keep?mib=8&times=10
//                       keeps the results of TextEncoder.encode: { kept, error }
//   /names?case=<id>    what is taken as a name (a String object, a label, a refused object)
//   /decode-keep?mib=15&times=10
//                       keeps the outputs of a decompression of mib MiB each
//   /digest-keep?mib=8&times=10
//                       keeps the digests of an 8 MiB buffer (32 bytes each)

const json = (value) => new Response(JSON.stringify(value), { headers: { "content-type": "application/json" } });
const errorOf = (e) => ({ name: String((e && e.name) || "?"), message: String((e && e.message) || e) });
const hex = (buffer) => Array.from(new Uint8Array(buffer)).map((b) => b.toString(16).padStart(2, "0")).join("");
const enc = new TextEncoder();
const MIB = 1024 * 1024;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

const readAll = async (readable) => {
  const reader = readable.getReader();
  let total = 0;
  const chunks = [];
  while (true) {
    const { done, value } = await reader.read();
    if (done) break;
    total += value.length;
    chunks.push(value);
  }
  return { total, chunks };
};

const compress = async (pieces, format) => {
  const cs = new CompressionStream(format);
  const writer = cs.writable.getWriter();
  const reading = readAll(cs.readable);
  for (const p of pieces) await writer.write(p);
  await writer.close();
  return reading;
};

const concat = (chunks, total) => {
  const out = new Uint8Array(total);
  let at = 0;
  for (const c of chunks) { out.set(c, at); at += c.length; }
  return out;
};

const num = (url, name, dflt) => {
  const v = url.searchParams.get(name);
  return v === null ? dflt : Number(v);
};

globalThis.default = {
  async fetch(request) {
    const url = new URL(request.url);
    const started = Date.now();
    const done = (body) => json({ ...body, ms: Date.now() - started });
    const name = url.pathname.slice(1);

    if (name === "pbkdf2") {
      const raw = (n) => (url.searchParams.get(n) === "NaN" ? NaN : num(url, n, 0));
      const iterations = raw("iterations");
      const length = raw("length");
      try {
        const key = await crypto.subtle.importKey("raw", enc.encode("password"), "PBKDF2", false, ["deriveBits"]);
        const bits = await crypto.subtle.deriveBits(
          { name: "PBKDF2", hash: url.searchParams.get("hash") || "SHA-256", salt: enc.encode("salt"), iterations },
          key,
          length,
        );
        return done({ ok: hex(bits) });
      } catch (e) {
        return done({ error: errorOf(e).name, message: errorOf(e).message });
      }
    }

    if (name === "pbkdf2-native") {
      const native = crypto.subtle.__nativePbkdf2DeriveBits;
      const iterations = num(url, "iterations", 0);
      const length = num(url, "length", 256);
      if (typeof native !== "function") return done({ native: typeof native });
      const pw = enc.encode("password");
      const salt = enc.encode("salt");
      const shapes = {
        "pw, salt, iterations, bits, hash": [pw, salt, iterations, length, "SHA-256"],
        "pw, salt, hash, iterations, bits": [pw, salt, "SHA-256", iterations, length],
        "hash, pw, salt, iterations, bits": ["SHA-256", pw, salt, iterations, length],
        "pw, salt, iterations, bytes, hash": [pw, salt, iterations, length / 8, "SHA-256"],
        "object": [{ password: pw, salt, iterations, length, hash: "SHA-256" }],
      };
      const out = [];
      for (const [shape, args] of Object.entries(shapes)) {
        try {
          let r = native.apply(crypto.subtle, args);
          if (r && typeof r.then === "function") r = await r;
          out.push({ shape, outcome: "returned " + (r && r.byteLength !== undefined ? r.byteLength + " bytes" : typeof r) });
        } catch (e) {
          out.push({ shape, outcome: "threw " + errorOf(e).name });
        }
      }
      return done({ shapes: out });
    }

    if (name === "text") {
      const kb = num(url, "kb", 64);
      let text = "";
      let i = 0;
      while (text.length < kb * 1024) text += JSON.stringify({ id: i, name: "item " + i, tags: ["a", "b"] }) + "\n", i++;
      text = text.slice(0, kb * 1024);
      try {
        const squeezed = await compress([enc.encode(text)], "gzip");
        const ds = new DecompressionStream("gzip");
        const w = ds.writable.getWriter();
        const reading = readAll(ds.readable);
        await w.write(concat(squeezed.chunks, squeezed.total));
        await w.close();
        const back = await reading;
        return done({ same: new TextDecoder().decode(concat(back.chunks, back.total)) === text, compressed: squeezed.total });
      } catch (e) {
        return done({ error: errorOf(e) });
      }
    }

    if (name === "bomb") {
      const mib = num(url, "mib", 20);
      let squeezed;
      try {
        const piece = new Uint8Array(MIB);
        squeezed = await compress(Array.from({ length: mib }, () => piece), "gzip");
      } catch (e) {
        return done({ compressError: errorOf(e) });
      }
      const bytes = concat(squeezed.chunks, squeezed.total);
      const ds = new DecompressionStream("gzip");
      const w = ds.writable.getWriter();
      const result = { compressed: bytes.length };
      const reading = readAll(ds.readable).then(
        (r) => { result.readable = { ok: r.total }; },
        (e) => { result.readable = { error: errorOf(e) }; },
      );
      try {
        await w.write(bytes);
        await w.close();
        result.writable = "ok";
      } catch (e) {
        result.writable = { error: errorOf(e) };
      }
      await reading;
      return done(result);
    }

    if (name === "codecs") {
      const n = num(url, "n", 17);
      const results = [];
      const writers = [];
      for (let i = 0; i < n; i++) {
        let phase = "make";
        try {
          const cs = new CompressionStream("gzip");
          phase = "write";
          const w = cs.writable.getWriter();
          await w.write(enc.encode("x"));
          writers.push({ cs, w });
          results.push("ok");
        } catch (e) {
          results.push("threw(" + phase + "): " + errorOf(e).name + ": " + errorOf(e).message);
        }
      }
      // End one, then another opens.
      let gaveBack = "no codec was open to end";
      if (writers.length > 0) {
        try {
          const first = writers[0];
          const reading = readAll(first.cs.readable);
          await first.w.close();
          await reading;
          const cs = new CompressionStream("gzip");
          const w = cs.writable.getWriter();
          await w.write(enc.encode("y"));
          gaveBack = "ok: a codec ended gave its place back";
          writers.push({ cs, w });
        } catch (e) {
          gaveBack = "threw: " + errorOf(e).name + ": " + errorOf(e).message;
        }
      }
      // Cancel one, then another opens.
      let afterCancel = "no codec was open to cancel";
      if (writers.length > 1) {
        try {
          await writers[1].cs.readable.cancel();
          const cs = new CompressionStream("gzip");
          const w = cs.writable.getWriter();
          await w.write(enc.encode("z"));
          afterCancel = "ok";
        } catch (e) {
          afterCancel = "threw: " + errorOf(e).name + ": " + errorOf(e).message;
        }
      }
      return done({ results, gaveBack, afterCancel });
    }

    if (name === "encode-keep" || name === "digest-keep") {
      const mib = num(url, "mib", 8);
      const times = num(url, "times", 10);
      const text = "x".repeat(mib * MIB);
      const kept = [];
      let error = null;
      try {
        for (let i = 0; i < times; i++) {
          if (name === "encode-keep") kept.push(enc.encode(text));
          else kept.push(await crypto.subtle.digest("SHA-256", new Uint8Array(mib * MIB)));
        }
      } catch (e) {
        error = errorOf(e);
      }
      return done({ kept: kept.length, error });
    }

    if (name === "decode-keep") {
      const mib = num(url, "mib", 15);
      const times = num(url, "times", 10);
      const kept = [];
      let error = null;
      try {
        const piece = new Uint8Array(MIB);
        const squeezed = await compress(Array.from({ length: mib }, () => piece), "gzip");
        const bytes = concat(squeezed.chunks, squeezed.total);
        for (let i = 0; i < times; i++) {
          const ds = new DecompressionStream("gzip");
          const w = ds.writable.getWriter();
          const reading = readAll(ds.readable);
          w.write(bytes).then(() => w.close()).catch(() => {});
          const r = await reading;
          kept.push(r.chunks);
        }
      } catch (e) {
        error = errorOf(e);
      }
      return done({ kept: kept.length, error });
    }

    if (name === "plain") return json({ plain: true });

    // ---- A: a native that copies what it is given -------------------------
    //   /copy?case=<digest|sign|verify|import|decode|compress|decompress|native-*>&pages=N
    //        the argument is a view on a WebAssembly.Memory of N pages
    //        answers { outcome: "threw"|"rejected"|"returned", name, message }
    //        (native-*: { shapes: n valid with a small view, big: [outcome] })
    //   /copy-ok   a 1 MiB view on a WebAssembly.Memory digested like the same bytes in a Uint8Array
    if (name === "copy-ok") {
      const mem = new WebAssembly.Memory({ initial: 16 });
      const view = new Uint8Array(mem.buffer);
      const plain = new Uint8Array(MIB);
      for (let i = 0; i < MIB; i++) { view[i] = (i * 31 + 7) & 255; plain[i] = view[i]; }
      const a = hex(await crypto.subtle.digest("SHA-256", view));
      const b = hex(await crypto.subtle.digest("SHA-256", plain));
      return done({ a, b, same: a === b });
    }

    if (name === "copy") {
      const which = url.searchParams.get("case");
      const pages = num(url, "pages", 1041);
      let view;
      try {
        view = new Uint8Array(new WebAssembly.Memory({ initial: pages }).buffer);
      } catch (e) {
        return done({ noMemory: errorOf(e) });
      }
      const outcomeOf = async (fn) => {
        try {
          let r = fn();
          if (r && typeof r.then === "function") {
            r = await Promise.race([r, new Promise((_, rej) => setTimeout(() => rej(new Error("TIMEOUT waiting")), 4000))]);
            return { outcome: "returned-async" };
          }
          return { outcome: "returned" };
        } catch (e) {
          const err = errorOf(e);
          return { outcome: "threw", name: err.name, message: err.message.slice(0, 200) };
        }
      };
      // A promise's rejection is told apart from a throw.
      const settled = async (fn) => {
        let p;
        try { p = fn(); } catch (e) { const err = errorOf(e); return { outcome: "threw", name: err.name, message: err.message.slice(0, 200) }; }
        try {
          await Promise.race([p, new Promise((_, rej) => setTimeout(() => rej(new Error("TIMEOUT waiting")), 4000))]);
          return { outcome: "returned" };
        } catch (e) {
          const err = errorOf(e);
          return { outcome: "rejected", name: err.name, message: err.message.slice(0, 200) };
        }
      };
      const hmacKey = () => crypto.subtle.importKey("raw", enc.encode("key"), { name: "HMAC", hash: "SHA-256" }, false, ["sign", "verify"]);
      if (which === "digest") return done(await settled(() => crypto.subtle.digest("SHA-256", view)));
      if (which === "sign") return done(await settled(async () => crypto.subtle.sign("HMAC", await hmacKey(), view)));
      if (which === "verify") {
        return done(await settled(async () => crypto.subtle.verify("HMAC", await hmacKey(), new Uint8Array(32), view)));
      }
      if (which === "verify-signature") {
        return done(await settled(async () => crypto.subtle.verify("HMAC", await hmacKey(), view, enc.encode("x"))));
      }
      if (which === "import") {
        return done(await settled(() => crypto.subtle.importKey("raw", view, { name: "HMAC", hash: "SHA-256" }, false, ["sign"])));
      }
      if (which === "decode") return done(await settled(() => new TextDecoder().decode(view)));
      if (which === "compress" || which === "decompress") {
        const stream = which === "compress" ? new CompressionStream("gzip") : new DecompressionStream("gzip");
        const writer = stream.writable.getWriter();
        const reading = readAll(stream.readable).then(() => "read-ok", (e) => "read-rejected " + errorOf(e).name);
        const write = await settled(() => writer.write(view));
        const read = await Promise.race([reading, new Promise((r) => setTimeout(() => r("read-waits"), 1500))]);
        return done({ ...write, read });
      }
      if (which.startsWith("native-")) {
        // A native called directly, one order of its arguments for each request
        // (`order`), the hash's name first and the view among the bytes it reads.
        //   probe=good|bad  a view of 32 bytes: the role's right bytes, or zeros;
        //                   answers { result } (what the native gave)
        //   otherwise       the view of `pages` pages, made once for the request
        // Answers { count, args, outcome ... }.
        const K = new Uint8Array(32).fill(7);
        const D = new Uint8Array(32).fill(9);
        const S = new Uint8Array(await crypto.subtle.sign("HMAC", await crypto.subtle.importKey("raw", K, { name: "HMAC", hash: "SHA-256" }, false, ["sign"]), D));
        const spec = {
          "native-digest": [crypto.subtle, "__nativeDigest", true, []],
          "native-hmac-sign": [crypto.subtle, "__nativeHmacSign", true, [["K", K], ["D", D]]],
          "native-hmac-verify": [crypto.subtle, "__nativeHmacVerify", true, [["K", K], ["S", S], ["D", D]]],
          "native-text-decode": [__ow, "textDecode", false, []],
        }[which];
        const [owner, fname, nameFirst, others] = spec;
        const fn = owner[fname];
        if (typeof fn !== "function") return done({ native: typeof fn });
        const lists = [];
        const choose = (items, n, chosen) => {
          if (chosen.length === n) { lists.push(chosen); return; }
          items.forEach((x, i) => choose(items.filter((_, j) => j !== i), n, [...chosen, x]));
        };
        const all = [...others, ["VIEW", null]];
        for (let n = 1; n <= all.length; n++) choose(all, n, []);
        const withView = lists.filter((l) => l.some((x) => x[0] === "VIEW"));
        const order = num(url, "order", 0);
        if (order >= withView.length) return done({ count: withView.length });
        const list = withView[order];
        const probe = url.searchParams.get("probe");
        let bytes;
        if (probe) {
          // The role the view plays, by its place among the bytes after the name.
          const roles = which === "native-hmac-verify" ? [K, S, D] : which === "native-hmac-sign" ? [K, D] : null;
          const at = list.findIndex((x) => x[0] === "VIEW");
          const right = roles && roles[at] ? roles[at] : new Uint8Array(32).fill(1);
          bytes = probe === "good" ? right.slice() : new Uint8Array(32);
        } else {
          bytes = view;
        }
        const args = list.map((x) => (x[0] === "VIEW" ? bytes : x[1]));
        if (nameFirst) args.unshift("SHA-256");
        const label = (nameFirst ? ["SHA-256"] : []).concat(list.map((x) => x[0])).join(",");
        if (probe) {
          try {
            let r = fn.apply(owner, args);
            if (r && typeof r.then === "function") r = await r;
            const text = r instanceof ArrayBuffer ? hex(r) : ArrayBuffer.isView(r) ? hex(r.buffer) : typeof r === "object" ? JSON.stringify(r) : String(r);
            return done({ count: withView.length, args: label, outcome: "returned", result: text.slice(0, 200) });
          } catch (e) {
            return done({ count: withView.length, args: label, outcome: "threw", name: errorOf(e).name });
          }
        }
        const o = await settled(() => fn.apply(owner, args));
        return done({ count: withView.length, args: label, ...o });
      }
      return done({ unknown: which });
    }

    if (name === "copy-ow-compression") {
      const pages = num(url, "pages", 1041);
      const view = new Uint8Array(new WebAssembly.Memory({ initial: pages }).buffer);
      const flag = url.searchParams.get("side") === "decompress";
      const id = __ow.compressionStart("gzip", flag);
      let out;
      try { __ow.compressionPush(id, view); out = { outcome: "returned" }; }
      catch (e) { out = { outcome: "threw", name: errorOf(e).name, message: errorOf(e).message.slice(0, 200) }; }
      try { __ow.compressionDrop(id); } catch (e) {}
      return done(out);
    }

    // ---- A, strings: a view where a name belongs ---------------------------------
    //   /name?i=<n>&pages=1041   the n-th place of a name, a view of `pages` pages put there
    //   answers { count, label, outcome: "threw"|"rejected"|"returned", name, message }
    if (name === "name") {
      const pages = num(url, "pages", 1041);
      const view = new Uint8Array(new WebAssembly.Memory({ initial: pages }).buffer);
      const data = enc.encode("some data");
      const key = enc.encode("key-of-16-bytes!");
      const sig = new Uint8Array(32);
      const pw = enc.encode("password");
      const salt = enc.encode("salt");
      const places = [
        ["__nativeDigest(view, data)", () => crypto.subtle.__nativeDigest(view, data)],
        ["__nativeHmacSign(view, key, data)", () => crypto.subtle.__nativeHmacSign(view, key, data)],
        ["__nativeHmacVerify(view, key, sig, data)", () => crypto.subtle.__nativeHmacVerify(view, key, sig, data)],
        ["__nativePbkdf2DeriveBits(view, pw, salt, 1, 256)", () => crypto.subtle.__nativePbkdf2DeriveBits(view, pw, salt, 1, 256)],
        ["__nativePbkdf2DeriveBits(pw, salt, view, 1, 256)", () => crypto.subtle.__nativePbkdf2DeriveBits(pw, salt, view, 1, 256)],
        ["__nativePbkdf2DeriveBits(pw, salt, 1, 256, view)", () => crypto.subtle.__nativePbkdf2DeriveBits(pw, salt, 1, 256, view)],
        ["__ow.compressionStart(view, false)", () => __ow.compressionStart(view, false)],
        ["__ow.compressionStart(view, true)", () => __ow.compressionStart(view, true)],
        ["__ow.textDecode(data, view)", () => __ow.textDecode(data, view)],
        ["crypto.subtle.digest(view, data)", () => crypto.subtle.digest(view, data)],
        ["crypto.subtle.importKey('raw', data, view, ...)", () => crypto.subtle.importKey("raw", data, view, false, ["sign"])],
        ["new TextDecoder(view)", () => new TextDecoder(view)],
        ["new CompressionStream(view)", () => new CompressionStream(view)],
        ["new DecompressionStream(view)", () => new DecompressionStream(view)],
      ];
      const i = num(url, "i", 0);
      if (i >= places.length) return done({ count: places.length });
      const [label, call] = places[i];
      let p;
      try { p = call(); } catch (e) { return done({ count: places.length, label, outcome: "threw", name: errorOf(e).name, message: errorOf(e).message.slice(0, 100) }); }
      try {
        const r = await Promise.race([Promise.resolve(p), sleep(4000).then(() => { throw new Error("TIMEOUT"); })]);
        if (typeof r === "number") { try { __ow.compressionDrop(r); } catch (e) {} }
        return done({ count: places.length, label, outcome: "returned" });
      } catch (e) {
        return done({ count: places.length, label, outcome: "rejected", name: errorOf(e).name, message: errorOf(e).message.slice(0, 100) });
      }
    }

    // ---- A, room: the copy counts against the room that is left -------------------
    //   /room   a 32 MiB Uint8Array of its own and 24 MiB of host-made buffers held
    //           (56 MiB together); then importKey("raw", view) and digest(view)
    //           answers { digestBefore, importKey: {outcome, name}, digestAfter }
    if (name === "room") {
      const view = new Uint8Array(32 * MIB);
      for (let i = 0; i < view.length; i += 4096) view[i] = (i / 4096) & 255;
      const out = {};
      try {
        out.digestBefore = hex(await crypto.subtle.digest("SHA-256", view));
        const text = "x".repeat(8 * MIB);
        const held = [enc.encode(text), enc.encode(text), enc.encode(text)];
        out.held = held.length;
        try {
          await crypto.subtle.importKey("raw", view, { name: "HMAC", hash: "SHA-256" }, false, ["sign"]);
          out.importKey = { outcome: "returned" };
        } catch (e) { out.importKey = { outcome: "rejected", ...errorOf(e) }; }
        try { out.digestAfter = hex(await crypto.subtle.digest("SHA-256", view)); }
        catch (e) { out.digestError = errorOf(e); }
      } catch (e) { out.error = errorOf(e); }
      return done(out);
    }

    // ---- a TextDecoder gives back the whole text --------------------------------
    //   /decode?case=<name>   answers { cps: [code points] } (or for the big texts
    //   { length, fnv, tail }), or { threw: <name> }
    if (name === "decode") {
      const which = url.searchParams.get("case");
      const ascii = (str) => Uint8Array.from(Array.from(str, (c) => c.charCodeAt(0)));
      const utf8 = (cp) => {
        if (cp < 0x80) return [cp];
        if (cp < 0x800) return [0xc0 | (cp >> 6), 0x80 | (cp & 63)];
        if (cp < 0x10000) return [0xe0 | (cp >> 12), 0x80 | ((cp >> 6) & 63), 0x80 | (cp & 63)];
        return [0xf0 | (cp >> 18), 0x80 | ((cp >> 12) & 63), 0x80 | ((cp >> 6) & 63), 0x80 | (cp & 63)];
      };
      const cpsOf = (text) => Array.from(text, (c) => c.codePointAt(0));
      const summary = (text) => {
        let h = 2166136261;
        let n = 0;
        const tail = [];
        for (const ch of text) {
          const cp = ch.codePointAt(0);
          h = Math.imul(h ^ cp, 16777619) >>> 0;
          n++;
          tail.push(cp);
          if (tail.length > 3) tail.shift();
        }
        return { length: n, fnv: h, tail };
      };
      try {
        if (which === "ffff") return done({ cps: cpsOf(new TextDecoder().decode(Uint8Array.of(255, 255, 255, 255))) });
        if (which === "pdf") {
          const bytes = Uint8Array.from([...ascii("%PDF binary "), 0xff, 0xfe, ...ascii(" through the SDK")]);
          return done({ cps: cpsOf(new TextDecoder().decode(bytes)) });
        }
        if (which === "windows-1252") {
          const bytes = Uint8Array.from({ length: 128 }, (_, i) => 0x80 + i);
          return done({ cps: cpsOf(new TextDecoder("windows-1252").decode(bytes)) });
        }
        if (which === "utf-16le") {
          const bytes = new Uint8Array(2000);
          for (let i = 0; i < 1000; i++) { const cp = 0x4e00 + i; bytes[2 * i] = cp & 255; bytes[2 * i + 1] = cp >> 8; }
          return done({ cps: cpsOf(new TextDecoder("utf-16le").decode(bytes)) });
        }
        if (which === "three-byte") {
          const bytes = [];
          for (let i = 0; i < 200000; i++) for (const b of utf8(0x4e00 + (i % 1000))) bytes.push(b);
          return done(summary(new TextDecoder().decode(Uint8Array.from(bytes))));
        }
        if (which === "straddle") {
          const bytes = [];
          for (let i = 0; i < 65534; i++) bytes.push(0x61);
          for (const b of utf8(0x1f600)) bytes.push(b);
          while (bytes.length < 70000) bytes.push(0x62);
          return done(summary(new TextDecoder().decode(Uint8Array.from(bytes))));
        }
        if (which === "fatal-first" || which === "fatal-late") {
          const bytes = new Uint8Array(which === "fatal-first" ? 10 : 100002).fill(0x61);
          bytes[bytes.length - 1] = 0xff;
          if (which === "fatal-first") bytes[0] = 0xff;
          try { new TextDecoder("utf-8", { fatal: true }).decode(bytes); return done({ threw: null }); }
          catch (e) { return done({ threw: errorOf(e).name }); }
        }
        if (which === "bom") {
          const bytes = Uint8Array.of(0xef, 0xbb, 0xbf, 0x61, 0x62);
          return done({ dropped: cpsOf(new TextDecoder().decode(bytes)), kept: cpsOf(new TextDecoder("utf-8", { ignoreBOM: true }).decode(bytes)) });
        }
        if (which === "incomplete") return done({ cps: cpsOf(new TextDecoder().decode(Uint8Array.of(0x61, 0xe2, 0x82))) });
        if (which === "stream") {
          const d = new TextDecoder();
          const first = d.decode(Uint8Array.of(0xe2, 0x82), { stream: true });
          const second = d.decode(Uint8Array.of(0xac));
          return done({ cps: cpsOf(first + second), first: cpsOf(first) });
        }
        return done({ unknown: which });
      } catch (e) { return done({ error: errorOf(e) }); }
    }

    // ---- E: what the code lets go is given back ----------------------------------
    if (name === "release") {
      let a = new Uint8Array(40 * MIB);
      const text = "x".repeat(30 * MIB);
      const out = {};
      try { new TextEncoder().encode(text); out.first = "returned"; } catch (e) { out.first = errorOf(e); }
      a = null;
      try { out.second = { length: new TextEncoder().encode(text).length }; } catch (e) { out.second = errorOf(e); }
      return done(out);
    }

    // ---- B: a value the host reads whole -----------------------------------
    //   /read?op=<op>&value=<props|sparse|numbers|deep>
    //   op: urlpattern-new, urlpattern-base, urlpattern-test, urlpattern-exec,
    //       ow-parse, ow-parse-base, ow-process, ow-process-base
    //   answers { built, outcome: "returned"|"threw", name, message, callMs }
    //   /urlpattern-ok   an ordinary init still matches
    if (name === "urlpattern-ok") {
      const p = new URLPattern({ pathname: "/a/:b" });
      const m = p.exec("http://x.example/a/1");
      return done({ test: p.test("http://x.example/a/1"), miss: p.test("http://x.example/b/1"), b: m && m.pathname.groups.b });
    }

    if (name === "read") {
      const op = url.searchParams.get("op");
      const kind = url.searchParams.get("value");
      let x;
      try {
        if (kind === "props") { x = {}; for (let i = 0; i < 100000; i++) x["p" + i] = i; }
        else if (kind === "sparse") x = new Array(2 ** 32 - 1);
        else if (kind === "numbers") x = Array.from({ length: 100000 }, (_, i) => i);
        else if (kind === "deep") {
          // Built from the inside so the code's own stack is not the thing under test.
          let inner = {};
          for (let d = 0; d < 1000; d++) {
            const o = {};
            for (let i = 0; i < 99; i++) o["k" + i] = i;
            o.next = inner;
            inner = o;
          }
          x = inner;
        } else return done({ unknown: kind });
      } catch (e) {
        return done({ built: false, error: errorOf(e) });
      }
      const base = "http://a.example/";
      const ops = {
        "urlpattern-new": () => new URLPattern(x),
        "urlpattern-base": () => new URLPattern(x, base),
        "urlpattern-test": () => new URLPattern({ pathname: "/a" }).test(x),
        "urlpattern-exec": () => new URLPattern({ pathname: "/a" }).exec(x),
        "urlpattern-test-base": () => new URLPattern({ pathname: "/a" }).test(x, base),
        "ow-parse": () => __ow.urlPatternParse(x),
        "ow-parse-base": () => __ow.urlPatternParse(x, base),
        "ow-process": () => __ow.urlPatternProcessInput(x),
        "ow-process-base": () => __ow.urlPatternProcessInput(x, base),
      };
      const call = ops[op];
      if (!call) return done({ unknown: op });
      const t = Date.now();
      try {
        call();
        return done({ built: true, outcome: "returned", callMs: Date.now() - t });
      } catch (e) {
        return done({ built: true, outcome: "threw", ...errorOf(e), message: errorOf(e).message.slice(0, 200), callMs: Date.now() - t });
      }
    }

    // ---- D: codecs are opened by the first chunk written ---------------------
    //   /codecs-unused   100 Compression and 100 DecompressionStreams never
    //                    written to, then a 201st used for a round trip;
    //                    new CompressionStream("nope") throws when made
    //   /codecs-sixteen  16 streams each given one chunk and left open, a 17th
    //                    given its first chunk, then the places given back
    const within = (promise, ms, what) =>
      Promise.race([promise.then((v) => ({ ok: v === undefined ? "undefined" : v }), (e) => ({ error: errorOf(e) })), sleep(ms).then(() => ({ waits: what }))]);
    const gunzip = async (bytes) => {
      const ds = new DecompressionStream("gzip");
      const w = ds.writable.getWriter();
      const reading = readAll(ds.readable);
      await w.write(bytes);
      await w.close();
      const r = await reading;
      return new TextDecoder().decode(concat(r.chunks, r.total));
    };

    if (name === "codecs-unused") {
      const out = {};
      try {
        const unused = [];
        for (let i = 0; i < 100; i++) { unused.push(new CompressionStream("gzip")); unused.push(new DecompressionStream("gzip")); }
        out.made = unused.length;
      } catch (e) { out.madeError = errorOf(e); }
      try {
        const squeezed = await compress([enc.encode("a hundred and one streams")], "gzip");
        out.back = await gunzip(concat(squeezed.chunks, squeezed.total));
      } catch (e) { out.usedError = errorOf(e); }
      try { new CompressionStream("nope"); out.nope = "made"; } catch (e) { out.nope = "threw " + errorOf(e).name; }
      try { new DecompressionStream("nope"); out.nopeD = "made"; } catch (e) { out.nopeD = "threw " + errorOf(e).name; }
      return done(out);
    }

    if (name === "codecs-sixteen") {
      const out = {};
      const live = [];
      const texts = [];
      for (let i = 0; i < 16; i++) {
        const cs = new CompressionStream("gzip");
        const w = cs.writable.getWriter();
        const reading = readAll(cs.readable);
        texts.push("stream number " + i + " ");
        await w.write(enc.encode(texts[i]));
        live.push({ w, reading });
      }
      // The 17th.
      const cs = new CompressionStream("gzip");
      const w = cs.writable.getWriter();
      const reader = cs.readable.getReader();
      out.seventeenthWrite = await within(w.write(enc.encode("17")), 2000, "write");
      out.seventeenthRead = await within(reader.read(), 2000, "read");
      // One of the sixteen ends: its place is given back.
      const first = live[0];
      await first.w.write(enc.encode("and more"));
      await first.w.close();
      const firstDone = await first.reading;
      const cs2 = new CompressionStream("gzip");
      const w2 = cs2.writable.getWriter();
      const reading2 = readAll(cs2.readable);
      out.afterEnd = await within(w2.write(enc.encode("taken")), 2000, "write");
      // The rest go on to their ends with the right bytes (all ended, and the new
      // one too, before any is decompressed: a decompression is a codec as well).
      const squeezed = [firstDone];
      try {
        for (let i = 1; i < 16; i++) {
          await live[i].w.write(enc.encode("and more"));
          await live[i].w.close();
          squeezed.push(await live[i].reading);
        }
        await w2.close();
        await reading2;
        const backs = [];
        for (const r of squeezed) backs.push(await gunzip(concat(r.chunks, r.total)));
        out.backs = backs;
        out.expected = texts.map((t) => t + "and more");
      } catch (e) { out.endError = errorOf(e); }
      return done(out);
    }

    // ---- E: only what is still held counts -------------------------------------
    //   /loop-encode, /loop-compress, /loop-random: 100 times, keeping none
    //   /hold-then-read: buffers held up to just under 64 MiB, then the request's
    //        body read with getReader(), counting bytes and keeping no chunk
    if (name === "loop-encode") {
      const text = "x".repeat(MIB);
      let n = 0;
      try { for (let i = 0; i < 100; i++) { new TextEncoder().encode(text); n++; } }
      catch (e) { return done({ n, error: errorOf(e) }); }
      return done({ n });
    }
    if (name === "loop-random") {
      let n = 0;
      try { for (let i = 0; i < 100; i++) { crypto.getRandomValues(new Uint8Array(65536)); n++; } }
      catch (e) { return done({ n, error: errorOf(e) }); }
      return done({ n });
    }
    if (name === "loop-compress") {
      let n = 0;
      let outBytes = 0;
      try {
        const cs = new CompressionStream("gzip");
        const writer = cs.writable.getWriter();
        const reader = cs.readable.getReader();
        const reading = (async () => { for (;;) { const { done: d, value } = await reader.read(); if (d) return; outBytes += value.length; } })();
        const text = "y".repeat(MIB);
        for (let i = 0; i < 100; i++) { await writer.write(enc.encode(text)); n++; }
        await writer.close();
        await reading;
      } catch (e) { return done({ n, outBytes, error: errorOf(e) }); }
      return done({ n, outBytes });
    }
    if (name === "hold-then-read") {
      const held = [];
      let heldBytes = 0;
      // Buffers the host makes (TextEncoder.encode) throw a RangeError at the bound;
      // one the code makes past it would end the request.
      for (const piece of [8 * MIB, MIB, 64 * 1024]) {
        const text = "x".repeat(piece);
        try { for (;;) { held.push(enc.encode(text)); heldBytes += piece; } } catch (e) {}
      }
      let counted = 0;
      let error = null;
      let ended = false;
      try {
        const reader = request.body.getReader();
        for (;;) {
          const { done: d, value } = await reader.read();
          if (d) { ended = true; break; }
          counted += value.length;
        }
      } catch (e) { error = errorOf(e); }
      return done({ heldMiB: heldBytes / MIB, held: held.length, counted, ended, error });
    }

    // ---- F: a TransformStream whose transform throws -----------------------------
    //   /transform?kind=throws|rejects|works
    if (name === "transform") {
      const kind = url.searchParams.get("kind");
      const transformer = {
        throws: { transform() { throw new Error("boom"); } },
        rejects: { transform() { return Promise.reject(new Error("boom")); } },
        works: { transform(chunk, controller) { controller.enqueue(String(chunk).toUpperCase()); } },
      }[kind];
      const ts = new TransformStream(transformer);
      const writer = ts.writable.getWriter();
      const reader = ts.readable.getReader();
      const first = within(writer.write("a"), 1000, "write");
      const read = within(reader.read(), 1000, "read");
      const out = { write: await first, read: await read };
      if (kind === "works") {
        const second = within(writer.write("b"), 1000, "write");
        const read2 = within(reader.read(), 1000, "read");
        out.write2 = await second;
        out.read2 = await read2;
      }
      return done(out);
    }

    // ---- A, what is taken as a name -------------------------------------------------
    //   /names?case=<id>   one case; answers { outcome: "returned"|"threw", name, message, n, ... }
    //   `n` counts the calls of a conversion of the code's (toString, valueOf, Symbol.toPrimitive).
    //   A throw and a rejection are both "threw"; a call that waits 4 s is "threw" with name TIMEOUT.
    if (name === "names") {
      const which = url.searchParams.get("case");
      let n = 0;
      const text = "Hello, names! ".repeat(20);
      const data = enc.encode("some data");
      const spy = (v) => ({
        toString() { n++; return v; },
        valueOf() { n++; return v; },
        [Symbol.toPrimitive]() { n++; return v; },
      });
      const attempt = async (fn) => {
        try {
          const v = await Promise.race([
            Promise.resolve().then(fn),
            sleep(4000).then(() => { throw { name: "TIMEOUT", message: "waits 4 s" }; }),
          ]);
          return { outcome: "returned", ...v };
        } catch (e) {
          return { outcome: "threw", ...errorOf(e) };
        }
      };
      const inflate = async (bytes, format) => {
        const ds = new DecompressionStream(format);
        const w = ds.writable.getWriter();
        const reading = readAll(ds.readable);
        reading.catch(() => {});
        await w.write(bytes);
        await w.close();
        const r = await reading;
        return new TextDecoder().decode(concat(r.chunks, r.total));
      };
      const roundtrip = async (csFormat, dsFormat) => {
        const z = await compress([enc.encode(text)], csFormat);
        const bytes = concat(z.chunks, z.total);
        const back = await inflate(bytes, dsFormat);
        return { same: back === text, magic: hex(bytes.slice(0, 2)) };
      };
      const decoderOf = (label, bytes) => {
        const d = new TextDecoder(label);
        return { encoding: d.encoding, text: d.decode(bytes) };
      };
      const utf8 = enc.encode("h\u00e9llo");
      const e9 = new Uint8Array([0xe9]);
      const digestOf = async (alg) => ({ hex: hex(await crypto.subtle.digest(alg, data)) });
      const hmacOf = async (algorithm) => {
        const k = await crypto.subtle.importKey("raw", enc.encode("key"), algorithm, false, ["sign"]);
        return { hex: hex(await crypto.subtle.sign("HMAC", k, data)) };
      };
      const withProto = async (method) => {
        const original = String.prototype[method];
        String.prototype[method] = function () { n++; return "deflate"; };
        try {
          return await roundtrip(new String("gzip"), "gzip");
        } finally {
          String.prototype[method] = original;
        }
      };
      const longText = "a".repeat(2000);
      class S extends String {
        toString() { n++; return "nope"; }
        valueOf() { n++; return "nope"; }
      }
      const table = {
        "gzip-plain": () => roundtrip("gzip", "gzip"),
        "gzip-object": () => roundtrip(new String("gzip"), new String("gzip")),
        "decoder-plain": () => decoderOf("utf-8", utf8),
        "decoder-object": () => decoderOf(new String("utf-8"), utf8),
        "decoder-1252-plain": () => decoderOf("windows-1252", e9),
        "decoder-1252-object": () => decoderOf(new String("windows-1252"), e9),
        "digest-plain": () => digestOf("SHA-256"),
        "digest-object": () => digestOf(new String("SHA-256")),
        "digest-dict-object": () => digestOf({ name: new String("SHA-256") }),
        "hmac-plain": () => hmacOf({ name: "HMAC", hash: "SHA-256" }),
        "hmac-name-object": () => hmacOf({ name: new String("HMAC"), hash: "SHA-256" }),
        "hmac-hash-object": () => hmacOf({ name: "HMAC", hash: new String("SHA-256") }),
        "decoder-null": () => decoderOf(null, utf8),
        "decoder-undefined": () => decoderOf(undefined, utf8),
        "decoder-none": () => ({ encoding: new TextDecoder().encoding }),
        "decoder-1": () => decoderOf(1, utf8),
        "decoder-true": () => decoderOf(true, utf8),
        "long-decoder-plain": () => decoderOf(longText, utf8),
        "long-decoder-object": () => decoderOf(new String(longText), utf8),
        "long-compression-plain": () => roundtrip(longText, "gzip"),
        "long-compression-object": () => roundtrip(new String(longText), "gzip"),
        "long-digest-plain": () => digestOf(longText),
        "long-digest-object": () => digestOf(new String(longText)),
        "refuse-decoder-spy": () => decoderOf(spy("utf-8"), utf8),
        "refuse-compression-spy": () => roundtrip(spy("gzip"), "gzip"),
        "refuse-decoder-array": () => decoderOf(["utf-8"], utf8),
        "refuse-compression-view": () => roundtrip(new Uint8Array(4), "gzip"),
        "refuse-digest-spy": () => digestOf(spy("SHA-256")),
        "replaced-conversions": () => {
          const s = new String("gzip");
          s.toString = () => { n++; return "x".repeat(1e6); };
          s.valueOf = () => { n++; return "deflate"; };
          return roundtrip(s, s);
        },
        "subclass": () => decoderOf(new S("utf-8"), utf8),
        // These two change String.prototype for the rest of the isolate (put back in a `finally`).
        "proto-valueOf": () => withProto("valueOf"),
        "proto-toString": () => withProto("toString"),
      };
      const fn = table[which];
      if (!fn) return done({ unknown: which });
      const result = await attempt(fn);
      return done({ ...result, n });
    }

    return new Response("natives-bounds");
  },
};
