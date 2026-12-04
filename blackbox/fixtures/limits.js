// An Application for the tests of "Limits per request" (CONTRACT.md, the
// chapter of that name): each route uses one thing a limit bounds, as much
// as the test asks, through the raw interface. Its own database is made by
// the test (an own database with the harness's first tables).
//
//   GET /never                    never answers
//   GET /spin?ms=N                spins N ms (by the clock: about N ms of CPU)
//   GET /wait?ms=N&say=X          prints `waiting X` (when given), waits N ms on
//                                 a timer, then 200 { waited: N }
//   GET /body?mib=N               answers a body of N MiB of `a`
//   GET /heap?mib=N               fills the heap in pieces of 64,000 bytes to N MiB,
//                                 kept, then 200 { held: <MiB> }
//   GET /buffers?mib=N            keeps N ArrayBuffers of 1 MiB; 200 { kept,
//                                 threw } (`threw` the error's message, if any)
//   GET /encode?mib=N&times=T     keeps what `TextEncoder.encode` answers for
//                                 a string of N MiB, T times; 200 { kept,
//                                 threw, name } (`name` the error's, if any)
//   GET /sql?sql=S&say=X&ms=N     prints `waiting X` and waits N ms when given,
//                                 then one `query` of S on the own database as
//                                 the Application; 200 { answer } with the
//                                 rows summed up as { rows: <count>, bytes:
//                                 <length of the text of the rows> }
//   GET /tx-sql?sql=S             `tx.begin`, then S in the transaction;
//                                 200 { answer } summed up as above
//   GET /headers?n=N&bytes=B      answers N headers of B bytes each
//   GET /calls?n=N&round=R&op=O&args=J&then=M
//                                 makes N calls of operation O (default
//                                 `whoami`) with arguments J (JSON, default
//                                 {}), at most R (default 1,000) not yet
//                                 answered, then M more one at a time;
//                                 200 { counts, last, after } where counts
//                                 sums the answers of the N up by kind,
//                                 `after` those of the M, and `last` is the
//                                 answer of the last call
//   GET /mix                      three `query`s of `select generate_series(1, 2)`
//                                 on the own database, then 44 `whoami`s,
//                                 then spins without end
//   GET /big-args?op=O            one call of O with arguments of 8 MiB and a
//                                 byte; 200 { answer }
//   GET /set-limit-header         answers 200 with `x-vm-limit: cpu` of its own
//   GET /own-500                  answers 500 of its own with `x-vm-limit: time`
//   GET /oom                      `new Array(2**27).fill(0)`: one allocation in
//                                 one piece, which ends the engine process
//   GET /leave?sql=S&ms=N         starts one `query` of S, not awaited, waits
//                                 N ms when given (so that the query is under
//                                 way, not only made), and answers 200;
//                                 prints `left <kind>` when the query is
//                                 answered
//   GET /print-long?before=K&char=C&after=M&times=T
//                                 prints T times (default 1) one line of K
//                                 `a`s, then C (default none), then M `a`s;
//                                 200 { printed: <the line's length in
//                                 UTF-16 units> }
//   GET /throw-long?before=K&char=C&after=M
//                                 throws an Error whose message is that line
//   GET /answer-buffer?mib=N      makes a Uint8Array of N MiB, fills it with
//                                 `a`, and answers it whole as the body
//   GET /answer-pattern?bytes=N&kind=K
//                                 answers a body of exactly N bytes, byte i
//                                 being i % 251: K `whole` (default) a
//                                 Uint8Array made whole, K `stream` a
//                                 ReadableStream of pieces of 1 MiB
//   GET /throw                    throws
//   GET /reject                   rejects
//   GET /not-a-response           answers what is no Response

const MIB = 1024 * 1024;

const summed = (answer) => {
  if (answer && answer.ok && Array.isArray(answer.ok.rows)) {
    return { ok: { rows: answer.ok.rows.length, bytes: JSON.stringify(answer.ok.rows).length } };
  }
  return answer;
};

const kindOf = (answer) => {
  if (answer && answer.ok !== undefined) return "ok";
  if (answer && answer.error) return `error:${answer.error.kind}:${answer.error.limit || ""}`;
  if (answer && answer.refused) return `refused:${answer.refused.refusal && answer.refused.refusal.reason}`;
  return "other";
};

globalThis.default = {
  async fetch(request) {
    const url = new URL(request.url);
    const p = url.searchParams;
    const n = (name, fallback = 0) => Number(p.get(name) || fallback);
    const say = p.get("say");
    switch (url.pathname) {
      case "/never":
        return new Promise(() => {});
      case "/spin": {
        const until = Date.now() + n("ms");
        while (Date.now() < until) {
          // spin
        }
        return Response.json({ spun: n("ms") });
      }
      case "/wait":
        if (say) console.log(`waiting ${say}`);
        await new Promise((resolve) => setTimeout(resolve, n("ms")));
        return Response.json({ waited: n("ms") });
      case "/body":
        return new Response("a".repeat(n("mib") * MIB));
      case "/heap": {
        const kept = [];
        // Arrays of 8,000 numbers that are not small integers: 64,000 bytes
        // each on the heap, 16 to a MiB.
        for (let i = 0; i < n("mib") * 16; i++) kept.push(new Array(8000).fill(i + 0.5));
        return Response.json({ held: kept.length / 16 });
      }
      case "/buffers": {
        const kept = [];
        let threw = null;
        try {
          for (let i = 0; i < n("mib"); i++) kept.push(new ArrayBuffer(MIB));
        } catch (e) {
          threw = String((e && e.message) || e);
        }
        return Response.json({ kept: kept.length, threw });
      }
      case "/encode": {
        const kept = [];
        const text = "e".repeat(n("mib") * MIB);
        let threw = null;
        let name = null;
        try {
          for (let i = 0; i < n("times"); i++) kept.push(new TextEncoder().encode(text));
        } catch (e) {
          threw = String((e && e.message) || e);
          name = (e && e.name) || null;
        }
        return Response.json({ kept: kept.length, threw, name });
      }
      case "/sql": {
        if (say) console.log(`waiting ${say}`);
        if (n("ms") > 0) await new Promise((resolve) => setTimeout(resolve, n("ms")));
        const answer = await env.VM.invoke("query", { own: true, as: "application", sql: p.get("sql") });
        return Response.json({ answer: summed(answer) });
      }
      case "/tx-sql": {
        const began = await env.VM.invoke("tx.begin", { own: true, as: "application", access: "write" });
        const tx = began && began.ok && began.ok.tx;
        if (!tx) return Response.json({ began });
        const answer = await env.VM.invoke("query", { tx, sql: p.get("sql") });
        return Response.json({ answer: summed(answer) });
      }
      case "/headers": {
        const headers = new Headers();
        for (let i = 0; i < n("n"); i++) headers.set(`x-h-${i}`, "v".repeat(n("bytes", 1)));
        return new Response("many headers", { headers });
      }
      case "/calls": {
        const total = n("n");
        const round = n("round", 1000);
        const op = p.get("op") || "whoami";
        const args = JSON.parse(p.get("args") || "{}");
        const counts = {};
        let last = null;
        for (let made = 0; made < total; ) {
          const batch = [];
          for (let i = 0; i < round && made < total; i++, made++) {
            batch.push(Promise.resolve(env.VM.invoke(op, args)).catch((e) => ({ threw: String((e && e.message) || e) })));
          }
          for (const answer of await Promise.all(batch)) {
            const kind = kindOf(answer);
            counts[kind] = (counts[kind] || 0) + 1;
            last = answer;
          }
        }
        const after = {};
        for (let i = 0; i < n("then"); i++) {
          const answer = await env.VM.invoke(op, args);
          const kind = kindOf(answer);
          after[kind] = (after[kind] || 0) + 1;
          last = answer;
        }
        return Response.json({ counts, last, after });
      }
      case "/mix": {
        for (let i = 0; i < 3; i++) {
          await env.VM.invoke("query", { own: true, as: "application", sql: "select generate_series(1, 2)" });
        }
        for (let i = 0; i < 44; i++) await env.VM.invoke("whoami", {});
        for (;;) {
          // spin
        }
      }
      case "/big-args": {
        const answer = await env.VM.invoke(p.get("op"), { pad: "a".repeat(8 * MIB) });
        return Response.json({ answer });
      }
      case "/leave": {
        Promise.resolve(env.VM.invoke("query", { own: true, as: "application", sql: p.get("sql") })).then(
          (answer) => console.log(`left ${kindOf(answer)}`),
          () => console.log("left threw"),
        );
        if (n("ms") > 0) await new Promise((resolve) => setTimeout(resolve, n("ms")));
        return Response.json({ left: true });
      }
      case "/set-limit-header":
        return new Response("mine", { headers: { "x-vm-limit": "cpu" } });
      case "/own-500":
        return new Response("my own failure", { status: 500, headers: { "x-vm-limit": "time" } });
      case "/oom":
        return Response.json({ length: new Array(2 ** 27).fill(0).length });
      case "/print-long": {
        const line = "a".repeat(n("before")) + (p.get("char") || "") + "a".repeat(n("after"));
        for (let i = 0; i < n("times", 1); i++) console.log(line);
        return Response.json({ printed: line.length });
      }
      case "/throw-long":
        throw new Error("a".repeat(n("before")) + (p.get("char") || "") + "a".repeat(n("after")));
      case "/answer-buffer": {
        const body = new Uint8Array(n("mib") * MIB);
        body.fill(97);
        return new Response(body);
      }
      case "/answer-pattern": {
        const total = n("bytes");
        // Byte i is i % 251, made by doubling a first block (fast).
        const fillFrom = (into, start) => {
          const length = into.length;
          const first = Math.min(251, length);
          for (let i = 0; i < first; i++) into[i] = (start + i) % 251;
          let made = first;
          while (made < length) {
            // A period of 251: copying from 0 keeps the pattern, since
            // `made` is a multiple of 251 until the last copy.
            const take = Math.min(made, length - made);
            into.copyWithin(made, 0, take);
            made += take;
          }
          return into;
        };
        if ((p.get("kind") || "whole") === "stream") {
          let sent = 0;
          const stream = new ReadableStream({
            pull(controller) {
              if (sent >= total) {
                controller.close();
                return;
              }
              const take = Math.min(MIB, total - sent);
              controller.enqueue(fillFrom(new Uint8Array(take), sent));
              sent += take;
            },
          });
          return new Response(stream);
        }
        return new Response(fillFrom(new Uint8Array(total), 0));
      }
      case "/throw":
        throw new Error("thrown on purpose");
      case "/reject":
        return Promise.reject(new Error("rejected on purpose"));
      case "/not-a-response":
        return { not: "a response" };
    }
    return Response.json({ error: "no such route" }, { status: 404 });
  },
};
