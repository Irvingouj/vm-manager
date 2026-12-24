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
//
// What the engine process holds for a request beside its memory (stage D;
// `e` below is { name, message } of an error, the message's first 300
// characters):
//
//   GET /timers-bound?n=N&ms=M    N setTimeouts of M ms (default 10,001 of
//                                 50); { set, first: e | null, again: e |
//                                 null (one more at once), fired, twice
//                                 (callbacks run twice), refusedFired
//                                 (callbacks of refused ones run), after: e |
//                                 null (one more once all have fired) }
//   GET /timers-give-back         10,000 timeouts of 60 s, then: one more (`full`);
//                                 one cleared and one more (`afterClear`); an
//                                 interval (`intervalWhenFull`); all cleared;
//                                 9,999 timeouts and an interval of 10 ms:
//                                 one more (`fullWithInterval`), after five
//                                 ticks one more (`stillFull`), the interval
//                                 cleared and one more (`afterIntervalCleared`);
//                                 all cleared; 9,999 timeouts and one of
//                                 20 ms: one more (`fullBeforeFire`), once it
//                                 fired one more (`afterFire`); all cleared,
//                                 then 10,000 again (`setAgain`). Each e | null
//   GET /timers-native-set?n=N&ms=M&kind=K&leave=L
//                                 calls the runtime's own
//                                 __nativeScheduleTimeout (K `interval`:
//                                 __nativeScheduleInterval) N times with ids
//                                 of its own (1e9 + i) and M ms (default
//                                 60,000), going on past a throw; clears
//                                 those set unless L is 1; { set, thrown,
//                                 first: e | null }
//   GET /timers-set-clear?n=N&how=H
//                                 sets a timeout of 60 s and clears it, N
//                                 times in one turn: H `glue` setTimeout and
//                                 clearTimeout, H `native` the runtime's own
//                                 natives with ids of its own; then a timeout
//                                 of 10 ms awaited; { n, thrown, first,
//                                 firedAfter }
//   GET /timers-clear-none?n=N&how=H
//                                 one timeout that fired and one cleared, then
//                                 N clears in one turn of ids that are no
//                                 timer (never given, the fired one, the
//                                 cleared one, in turn); then a timeout of
//                                 10 ms awaited; { n, thrown, first,
//                                 firedAfter }
//   GET /timers-plain             timeouts of 30, 10 and 20 ms; an interval of
//                                 5 ms cleared after 100 ms; an interval that
//                                 clears itself at its third tick; a timeout
//                                 that clears itself; then 10,000 timeouts of
//                                 0 to 49 ms at once; { order, counts,
//                                 ticksAtClear, ticksAfter, selfTicks,
//                                 selfTimeout, fired }
//   GET /stream-reads?n=N&id=I    N calls of the runtime's own
//                                 __nativeStreamRead(I, callback) in one turn
//                                 (I default 987654321, no stream); then 300
//                                 ms; { n, threw, first, got: { error, done,
//                                 value, other } } (how the callbacks were
//                                 called)
//   POST /stream-read-twice?n=N   reads the request's body's own stream once
//                                 by __nativeStreamRead, then N more times in
//                                 the same turn; { stream: <type of its id>,
//                                 first: { error, done, bytes } | { threw },
//                                 threw, firstThrown, got }
//   GET /cancelled-reads          fills 64 callback places, probes the
//                                 next read, then reads after delivery
//   GET /after-stream-end         tries all three operations after both
//                                 terminal events; returns any accepted
//   GET /stream-ends?streams=S&times=T&mib=M&what=W&chunk=C
//                                 makes S streams of its own
//                                 (__responseStreamCreate) and gives each T
//                                 times: W `error` an error of M MiB
//                                 (__responseStreamError); W `end` an end
//                                 (__responseStreamEnd); W `chunk` an end,
//                                 then a chunk of C bytes
//                                 (__responseStreamWrite, default 65,536);
//                                 then cancels them; { streams, returned,
//                                 threw, first }
//   GET /stream-errored?bytes=B   answers a ReadableStream of its own that
//                                 gives one chunk of `a`s and then errors
//                                 with an Error whose message is B `e`s
//   GET /console-native?mib=M&times=T&level=L
//                                 hands one line of M MiB of `a` to the
//                                 runtime's own __console_log(L, line)
//                                 (default level 5, as console.log), T times;
//                                 { times }
//   GET /reject-long?before=K     the handler's promise rejects with an Error
//                                 whose message is K `a`s
//   GET /binding-name?binding=B&command=C&times=T
//                                 calls the runtime's own
//                                 __nativeBindingInvoke(B, C, {}, ...) T
//                                 times (default 1): B, C a text, or
//                                 `len:<n>` for n `b`s (B default `VM`, C
//                                 default `whoami`); { count, distinct:
//                                 [ outcome ] } where an outcome is { threw:
//                                 e } | { resolved: a } | { rejected: e,
//                                 refused: a | null } | { pending: true }
//                                 (none in 5 s), `a` an answer as { ok,
//                                 kind (its error's), reason (its
//                                 refusal's) }
//   GET /interval-zero?times=T   an interval of 0 ms counting its ticks; once it
//                                 has ticked T times (default 100) it is
//                                 cleared; 50 ms later { atClear, after }
//   GET /interval-zero-forever    an interval of 0 ms never cleared; never answers
//   GET /timer-same-id            sets a timeout of 60 s (setTimeout), sets it
//                                 again twice under its id by the native
//                                 (60 s), then 9,999 others by the native and
//                                 one more (`fillers`, `past`: e | null);
//                                 clears those, sets the id again by the
//                                 native at 20 ms and waits 300 ms; { fillers,
//                                 past, runs, firedAfterMs, setAfter (how many
//                                 of 10,000 could be set then) }
//   GET /read-in-turn?kind=K      K `own`: a stream of its own
//                                 (__responseStreamCreate) given the chunks
//                                 `one`, `two`, `three` and its end; K `body`:
//                                 the request's body. Read by
//                                 __nativeStreamRead, each read asked when
//                                 the one before was answered; { texts, end:
//                                 "done" | <error> | "threw: .." }
//   GET /calls-at-once?n=N&op=O   N calls of O (default `whoami`) in one turn,
//                                 none awaited; then all awaited, then one
//                                 more awaited; { made, threwAt (index of the
//                                 first that threw), threw, threwError,
//                                 counts (answers by kind), rejected (by
//                                 error name), rejectedAt (index of the
//                                 first rejected), after }
//   GET /hostile-all              announces when timers are pending, then
//                                 exercises clears, invalid reads, repeated
//                                 stream errors and the console native.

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

// ---- Stage D: what the engine process holds for a request ----------------

const errorOf = (e) => ({
  name: String((e && e.name) || typeof e),
  message: String((e && e.message) || e).slice(0, 300),
});
const waitMs = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
// A host call: while it is under way the engine thread serves others.
const yieldToHost = () => env.VM.invoke("whoami", {});
// Tries `make` (which sets a timer and answers its id); the id goes to
// `into` when it was set. Answers null, or the error.
const trySet = (make, into) => {
  try {
    into.push(make());
    return null;
  } catch (e) {
    return errorOf(e);
  }
};
const LONG = 60000;
const noop = () => {};
const clearAll = (ids) => {
  for (const id of ids.splice(0)) clearTimeout(id);
};

const readKinds = () => ({ error: 0, done: 0, value: 0, other: 0 });
const readCallback = (got) => (r) => {
  if (!r) got.other++;
  else if (r.error) got.error++;
  else if (r.done) got.done++;
  else if (r.value) got.value++;
  else got.other++;
};

const nativeSetMany = (n, ms, kind, leave) => {
  const schedule = kind === "interval" ? globalThis.__nativeScheduleInterval : globalThis.__nativeScheduleTimeout;
  const ids = [];
  let thrown = 0;
  let first = null;
  for (let i = 0; i < n; i++) {
    try {
      schedule(1e9 + i, ms);
      ids.push(1e9 + i);
    } catch (e) {
      thrown++;
      if (!first) first = errorOf(e);
    }
  }
  const set = ids.length;
  if (!leave) for (const id of ids) globalThis.__nativeClearTimer(id);
  return { set, thrown, first };
};

const setClearMany = (n, how, from = 0) => {
  let thrown = 0;
  let first = null;
  for (let i = from; i < from + n; i++) {
    try {
      if (how === "native") {
        globalThis.__nativeScheduleTimeout(3e9 + i, LONG);
        globalThis.__nativeClearTimer(3e9 + i);
      } else {
        clearTimeout(setTimeout(noop, LONG));
      }
    } catch (e) {
      thrown++;
      if (!first) first = errorOf(e);
    }
  }
  return { thrown, first };
};

const clearNoneMany = (n, how, fired, cleared, from = 0) => {
  const clear = how === "native" ? globalThis.__nativeClearTimer : clearTimeout;
  let thrown = 0;
  let first = null;
  for (let i = from; i < from + n; i++) {
    const id = i % 3 === 0 ? 2e9 + i : i % 3 === 1 ? fired : cleared;
    try {
      clear(id);
    } catch (e) {
      thrown++;
      if (!first) first = errorOf(e);
    }
  }
  return { thrown, first };
};

const readsMany = (n, id, got) => {
  let threw = 0;
  let first = null;
  // One callback for every read: the code's heap does not grow with them.
  const callback = readCallback(got);
  for (let i = 0; i < n; i++) {
    try {
      globalThis.__nativeStreamRead(id, callback);
    } catch (e) {
      threw++;
      if (!first) first = errorOf(e);
    }
  }
  return { threw, first };
};

// Gives each stream `times` of `what`; answers what the calls did.
const streamEnds = (ids, times, what, text, chunk) => {
  let returned = 0;
  let threw = 0;
  let first = null;
  const call = (f) => {
    try {
      const r = f();
      if (r && typeof r.then === "function") r.then(noop, noop);
      returned++;
    } catch (e) {
      threw++;
      if (!first) first = errorOf(e);
    }
  };
  for (const id of ids) {
    if (what === "chunk") call(() => globalThis.__responseStreamEnd(id));
    for (let t = 0; t < times; t++) {
      if (what === "error") call(() => globalThis.__responseStreamError(id, text));
      else if (what === "end") call(() => globalThis.__responseStreamEnd(id));
      else call(() => globalThis.__responseStreamWrite(id, chunk));
    }
  }
  return { returned, threw, first };
};

const cancelAll = (ids) => {
  for (const id of ids) {
    try {
      globalThis.__nativeStreamCancel(id);
    } catch (_) {
      // gone already
    }
  }
};

// What an answer of the host is, without the names it repeats: { ok }
// (whether it has one), { kind } of its error, { reason } of its refusal.
const answerOf = (v) => ({
  ok: !!(v && v.ok !== undefined),
  kind: (v && v.error && v.error.kind) || null,
  reason: (v && v.refused && v.refused.refusal && v.refused.refusal.reason) || null,
});

const bindingOutcome = (binding, command) =>
  new Promise((resolve) => {
    let guard = null;
    const settle = (outcome) => {
      if (guard !== null) clearTimeout(guard);
      resolve(outcome);
    };
    try {
      globalThis.__nativeBindingInvoke(
        binding,
        command,
        {},
        (v) => settle({ resolved: answerOf(v) }),
        (e) => settle({ rejected: errorOf(e), refused: e && e.refused ? answerOf({ refused: e.refused }) : null }),
      );
      guard = setTimeout(() => resolve({ pending: true }), 5000);
    } catch (e) {
      settle({ threw: errorOf(e) });
    }
  });

const runtimeQueues = async (path, p, n, request) => {
  switch (path) {
    case "/timers-bound": {
      const total = n("n", 10001);
      const ms = n("ms", 50);
      let set = 0;
      let fired = 0;
      let twice = 0;
      let refusedFired = 0;
      let first = null;
      const seen = new Set();
      const refused = new Set();
      let allFired;
      const done = new Promise((resolve) => (allFired = resolve));
      for (let i = 0; i < total; i++) {
        try {
          setTimeout(() => {
            if (refused.has(i)) refusedFired++;
            if (seen.has(i)) twice++;
            seen.add(i);
            fired++;
            if (fired === set) allFired();
          }, ms);
          set++;
        } catch (e) {
          refused.add(i);
          if (!first) first = errorOf(e);
        }
      }
      const stray = [];
      const again = trySet(() => setTimeout(noop, LONG), stray);
      if (set > 0) await done;
      clearAll(stray);
      const after = trySet(() => setTimeout(noop, 1), stray);
      await waitMs(100);
      return Response.json({ set, first, again, fired, twice, refusedFired, after });
    }
    case "/timers-give-back": {
      const ids = [];
      const out = {};
      for (let i = 0; i < 10000; i++) ids.push(setTimeout(noop, LONG));
      out.full = trySet(() => setTimeout(noop, LONG), ids);
      clearTimeout(ids.shift());
      out.afterClear = trySet(() => setTimeout(noop, LONG), ids);
      out.intervalWhenFull = trySet(() => setInterval(noop, LONG), ids);
      clearAll(ids);
      for (let i = 0; i < 9999; i++) ids.push(setTimeout(noop, LONG));
      let ticks = 0;
      let ticked;
      const fiveTicks = new Promise((resolve) => (ticked = resolve));
      const interval = setInterval(() => {
        ticks++;
        if (ticks === 5) ticked();
      }, 10);
      out.fullWithInterval = trySet(() => setTimeout(noop, LONG), ids);
      await fiveTicks;
      out.stillFull = trySet(() => setTimeout(noop, LONG), ids);
      clearInterval(interval);
      out.afterIntervalCleared = trySet(() => setTimeout(noop, LONG), ids);
      clearAll(ids);
      for (let i = 0; i < 9999; i++) ids.push(setTimeout(noop, LONG));
      let shortFired;
      const short = new Promise((resolve) => (shortFired = resolve));
      setTimeout(() => shortFired(), 20);
      out.fullBeforeFire = trySet(() => setTimeout(noop, LONG), ids);
      await short;
      out.afterFire = trySet(() => setTimeout(noop, LONG), ids);
      clearAll(ids);
      let setAgain = 0;
      out.setAgain = null;
      for (let i = 0; i < 10000 && out.setAgain === null; i++) {
        out.setAgain = trySet(() => setTimeout(noop, LONG), ids);
        if (out.setAgain === null) setAgain++;
      }
      out.setAgainCount = setAgain;
      clearAll(ids);
      return Response.json(out);
    }
    case "/timers-native-set":
      return Response.json(nativeSetMany(n("n"), n("ms", LONG), p.get("kind") || "timeout", p.get("leave") === "1"));
    case "/timers-set-clear": {
      const out = setClearMany(n("n"), p.get("how") || "glue");
      let firedAfter = false;
      await new Promise((resolve) => setTimeout(() => resolve((firedAfter = true)), 10));
      return Response.json({ n: n("n"), ...out, firedAfter });
    }
    case "/timers-clear-none": {
      const fired = await new Promise((resolve) => {
        const id = setTimeout(() => resolve(id), 1);
      });
      const cleared = setTimeout(noop, LONG);
      clearTimeout(cleared);
      const out = clearNoneMany(n("n"), p.get("how") || "glue", fired, cleared);
      let firedAfter = false;
      await new Promise((resolve) => setTimeout(() => resolve((firedAfter = true)), 10));
      return Response.json({ n: n("n"), ...out, firedAfter });
    }
    case "/timers-plain": {
      const order = [];
      const counts = {};
      const fire = (label) => {
        order.push(label);
        counts[label] = (counts[label] || 0) + 1;
      };
      setTimeout(() => fire("t30"), 30);
      setTimeout(() => fire("t10"), 10);
      setTimeout(() => fire("t20"), 20);
      let ticks = 0;
      const interval = setInterval(() => ticks++, 5);
      let selfTicks = 0;
      const self = setInterval(() => {
        selfTicks++;
        if (selfTicks === 3) clearInterval(self);
      }, 5);
      let selfTimeout = 0;
      const own = setTimeout(() => {
        selfTimeout++;
        clearTimeout(own);
      }, 5);
      await waitMs(100);
      const ticksAtClear = ticks;
      clearInterval(interval);
      await waitMs(100);
      const ticksAfter = ticks;
      let fired = 0;
      let all;
      const allFired = new Promise((resolve) => (all = resolve));
      for (let i = 0; i < 10000; i++) {
        setTimeout(() => {
          fired++;
          if (fired === 10000) all();
        }, i % 50);
      }
      await allFired;
      await waitMs(50);
      return Response.json({ order, counts, ticksAtClear, ticksAfter, selfTicks, selfTimeout, fired });
    }
    case "/stream-reads": {
      const got = readKinds();
      const out = readsMany(n("n"), Number(p.get("id") || 987654321), got);
      await waitMs(300);
      return Response.json({ n: n("n"), ...out, got });
    }
    case "/stream-read-twice": {
      const id = request.body && request.body._nativeStreamId;
      let first = null;
      let firstDone;
      const firstSettled = new Promise((resolve) => (firstDone = resolve));
      try {
        globalThis.__nativeStreamRead(id, (r) => {
          first = r
            ? { error: r.error ? String(r.error).slice(0, 300) : null, done: !!r.done, bytes: r.value ? r.value.length : null }
            : { other: true };
          firstDone();
        });
      } catch (e) {
        first = { threw: errorOf(e) };
        firstDone();
      }
      const got = readKinds();
      const out = readsMany(n("n", 1), id, got);
      await Promise.race([firstSettled, waitMs(5000)]);
      await waitMs(300);
      return Response.json({ stream: typeof id, first, threw: out.threw, firstThrown: out.first, got });
    }
    case "/cancelled-reads": {
      // Stay in one turn so that cancelling the stream frees its open
      // stream slot while the read callback is still outstanding.
      let callbacks = 0;
      let done;
      const delivered = new Promise((resolve) => (done = resolve));
      const attempt = (callback) => {
        const id = globalThis.__responseStreamCreate();
        try {
          globalThis.__nativeStreamRead(id, callback);
          return null;
        } catch (error) {
          return errorOf(error);
        } finally {
          globalThis.__nativeStreamCancel(id);
        }
      };
      for (let i = 0; i < 64; i++) {
        const early = attempt(() => {
          if (++callbacks === 64) done();
        });
        if (early) return Response.json({ early, at: i });
      }
      const before = callbacks;
      let extra = 0;
      const refused = attempt(() => extra++);
      await Promise.race([delivered, waitMs(5000)]);
      const next = globalThis.__responseStreamCreate();
      globalThis.__responseStreamEnd(next);
      const retry = await Promise.race([
        new Promise((resolve) => globalThis.__nativeStreamRead(next, resolve)),
        waitMs(5000),
      ]);
      return Response.json({ before, refused, callbacks, extra, done: !!retry?.done });
    }
    case "/after-stream-end": {
      const calls = {
        end: (id) => globalThis.__responseStreamEnd(id),
        error: (id) => globalThis.__responseStreamError(id, "closed"),
        chunk: (id) => globalThis.__responseStreamWrite(id, new Uint8Array([1])),
      };
      const accepted = [];
      for (const finish of ["end", "error"]) {
        for (const [name, call] of Object.entries(calls)) {
          const id = globalThis.__responseStreamCreate();
          if ((await calls[finish](id)) === false) throw new Error("first close refused");
          try {
            const answer = await call(id);
            if (answer !== false && !answer?.error) accepted.push(`${name} after ${finish}`);
          } catch (_) {
            // A thrown error or rejected promise is also a refusal.
          }
          cancelAll([id]);
        }
      }
      return Response.json({ accepted });
    }
    case "/stream-ends": {
      const ids = [];
      for (let s = 0; s < n("streams", 16); s++) ids.push(globalThis.__responseStreamCreate());
      const what = p.get("what") || "error";
      const text = what === "error" ? "e".repeat(n("mib", 1) * MIB) : null;
      const chunk = what === "chunk" ? new Uint8Array(n("chunk", 65536)) : null;
      const out = streamEnds(ids, n("times", 17), what, text, chunk);
      cancelAll(ids);
      return Response.json({ streams: ids.length, ...out });
    }
    case "/stream-errored": {
      const errorText = "e".repeat(n("bytes", 10));
      let given = false;
      return new Response(
        new ReadableStream({
          pull(controller) {
            if (!given) {
              given = true;
              controller.enqueue(new TextEncoder().encode("a".repeat(1000)));
              return;
            }
            controller.error(new Error(errorText));
          },
        }),
      );
    }
    case "/console-native": {
      const line = "a".repeat(n("mib", 32) * MIB);
      const level = n("level", 5);
      for (let i = 0; i < n("times", 1); i++) globalThis.__console_log(level, line);
      return Response.json({ times: n("times", 1) });
    }
    case "/reject-long":
      return Promise.reject(new Error("a".repeat(n("before"))));
    case "/binding-name": {
      const make = (spec, fallback) => {
        const text = spec === null ? fallback : spec;
        return text.startsWith("len:") ? "b".repeat(Number(text.slice(4))) : text;
      };
      const binding = make(p.get("binding"), "VM");
      const command = make(p.get("command"), "whoami");
      const distinct = new Map();
      const times = n("times", 1);
      for (let i = 0; i < times; i++) {
        const outcome = await bindingOutcome(binding, command);
        distinct.set(JSON.stringify(outcome), outcome);
      }
      return Response.json({ count: times, distinct: [...distinct.values()] });
    }
    case "/interval-zero": {
      const times = n("times", 100);
      let count = 0;
      let reached;
      const enough = new Promise((resolve) => (reached = resolve));
      const id = setInterval(() => {
        count++;
        if (count === times) reached();
      }, 0);
      await enough;
      clearInterval(id);
      const atClear = count;
      await waitMs(50);
      return Response.json({ atClear, after: count });
    }
    case "/interval-zero-forever": {
      let count = 0;
      setInterval(() => count++, 0);
      return new Promise(() => {});
    }
    case "/timer-same-id": {
      let runs = 0;
      let started = 0;
      let firedAfterMs = null;
      const id = setTimeout(() => {
        runs++;
        firedAfterMs = Date.now() - started;
      }, LONG);
      globalThis.__nativeScheduleTimeout(id, LONG);
      globalThis.__nativeScheduleTimeout(id, LONG);
      const fillers = [];
      let past = null;
      for (let i = 0; i < 9999; i++) {
        try {
          globalThis.__nativeScheduleTimeout(6e9 + i, LONG);
          fillers.push(6e9 + i);
        } catch (e) {
          past = errorOf(e);
          break;
        }
      }
      try {
        globalThis.__nativeScheduleTimeout(7e9, LONG);
        fillers.push(7e9);
      } catch (e) {
        past = past || errorOf(e);
      }
      const filled = fillers.length;
      for (const f of fillers.splice(0)) globalThis.__nativeClearTimer(f);
      started = Date.now();
      globalThis.__nativeScheduleTimeout(id, 20);
      await waitMs(300);
      let setAfter = 0;
      for (let i = 0; i < 10000; i++) {
        try {
          globalThis.__nativeScheduleTimeout(8e9 + i, LONG);
          fillers.push(8e9 + i);
          setAfter++;
        } catch (_) {
          break;
        }
      }
      for (const f of fillers.splice(0)) globalThis.__nativeClearTimer(f);
      return Response.json({ fillers: filled, past, runs, firedAfterMs, setAfter });
    }
    case "/read-in-turn": {
      const kind = p.get("kind") || "own";
      let id;
      if (kind === "own") {
        id = globalThis.__responseStreamCreate();
        for (const t of ["one", "two", "three"]) {
          const w = globalThis.__responseStreamWrite(id, new TextEncoder().encode(t));
          if (w && typeof w.then === "function") await w;
        }
        globalThis.__responseStreamEnd(id);
      } else {
        id = request.body && request.body._nativeStreamId;
      }
      const texts = [];
      let end = null;
      for (let i = 0; i < 100 && end === null; i++) {
        let r;
        try {
          r = await new Promise((resolve) => globalThis.__nativeStreamRead(id, resolve));
        } catch (e) {
          end = "threw: " + errorOf(e).message;
          break;
        }
        if (!r) end = "nothing";
        else if (r.error) end = String(r.error).slice(0, 300);
        else if (r.done) end = "done";
        else texts.push(new TextDecoder().decode(r.value));
      }
      return Response.json({ texts, end });
    }
    case "/calls-at-once": {
      const op = p.get("op") || "whoami";
      const promises = [];
      let threwAt = null;
      let threw = 0;
      let threwError = null;
      for (let i = 0; i < n("n"); i++) {
        try {
          promises.push(env.VM.invoke(op, {}));
        } catch (e) {
          if (threwAt === null) {
            threwAt = i;
            threwError = errorOf(e);
          }
          threw++;
        }
      }
      // A real operation just past the bound would have an Operation log
      // entry if admitted. The native must also refuse synchronously.
      let nativeError = null;
      if (p.has("probe")) {
        try {
          globalThis.__nativeBindingInvoke(
            "VM", "query", { own: true, as: "user", sql: "select 1" }, noop, noop,
          );
        } catch (error) {
          nativeError = errorOf(error).name;
        }
      }
      const made = promises.length;
      const counts = {};
      const rejected = {};
      const settled = await Promise.allSettled(promises);
      let rejectedAt = null;
      for (const [i, s] of settled.entries()) {
        if (s.status === "rejected" && rejectedAt === null) rejectedAt = i;
        if (s.status === "fulfilled") {
          const kind = kindOf(s.value);
          counts[kind] = (counts[kind] || 0) + 1;
        } else {
          const name = (s.reason && s.reason.name) || "?";
          rejected[name] = (rejected[name] || 0) + 1;
        }
      }
      let after;
      try {
        after = kindOf(await env.VM.invoke(op, {}));
      } catch (e) {
        after = "threw " + errorOf(e).name;
      }
      return Response.json({ made, threwAt, threw, threwError, counts, rejected, rejectedAt, after, nativeError });
    }
    case "/hostile-all": {
      const count = 10000;
      const timers = nativeSetMany(count + 1, LONG, "timeout", true);
      // Use one of the timer places for the wait itself.
      globalThis.__nativeClearTimer(1e9);
      console.log("hostile started");
      await waitMs(1500);
      for (let i = 1; i < timers.set; i++) globalThis.__nativeClearTimer(1e9 + i);
      const out = { timers };
      out.setclear = setClearMany(count, "native");
      out.clearnone = clearNoneMany(count, "native", 5e9, 5e9 + 1);
      out.reads = readsMany(count, 987654321, readKinds());
      await yieldToHost();
      const ids = [];
      for (let s = 0; s < 16; s++) ids.push(globalThis.__responseStreamCreate());
      out.errors = streamEnds(ids, 2, "error", "e".repeat(MIB), null);
      cancelAll(ids);
      globalThis.__console_log(5, "a".repeat(MIB));
      return Response.json({ steps: out });
    }
  }
  return undefined;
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
    const queued = await runtimeQueues(url.pathname, p, n, request);
    if (queued !== undefined) return queued;
    return Response.json({ error: "no such route" }, { status: 404 });
  },
};
