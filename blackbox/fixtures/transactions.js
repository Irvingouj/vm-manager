// An Application that runs the host's transaction operations (CONTRACT.md,
// "Transactions: Through the raw interface") as the test scripts them, and
// answers what the host said. It adds nothing to the arguments but the ids
// it was told to keep: each step's arguments are passed to
// env.VM.invoke(<operation>, ...) as the test sent them, with every
// { "$ref": "<name>" } inside them replaced by the value kept under that
// name.
//
// POST / with JSON { "steps": [ <step>, ... ] }, run one after another:
// With "returnImmediately": true and a single operation, send a prepared
// response as soon as its host call settles, even if the call failed.
//
//   { "op": "<operation>", "args": { ... },
//     "save": "<name>",       keep answer.ok.tx under <name>
//     "saveRow": "<name>",    keep answer.ok.rows[0][0] under <name>
//     "padParam": <n>,        pass `params: [<n> times "a">]` (made here,
//                             so that the test sends no such body)
//     "summed": true }        answer { ok: { rows: <count>, chars: <the
//                             length of every text cell together>, first:
//                             <char code of the first cell's first
//                             character>, last: <of its last> } } in place
//                             of the rows (a large result is not sent back)
//   { "sleep": <ms> }         wait, with no statement running
//   { "together": [ <step>, ... ] }
//                             every inner step made before any is awaited;
//                             its answer is the array of theirs
//   { "first": [ <step>, ... ] }
//                             as together, but return the first answer
//                             while the other calls are still pending
//   { "throw": "<message>" }  throw an Error, not caught: the request fails
//   { "oom": true }           `new Array(2**27).fill(0)`: the engine ends
//                             its process (blackbox/tests/process_fault_operations.rs)
//   { "fire": <step> }        make the inner step and do not await it;
//                             answers { fired: true }
//   { "later": { "delayMs": <n>, "steps": [ <step>, ... ] } }
//                             arms a timer that runs these steps after the
//                             request has ended, with the names kept so far,
//                             and prints "LEFTOVER <json of their answers>"
//                             (printing is the only way such code could tell
//                             anyone); answers { armed: true }
//
// A step's answer is what invoke resolved to, or { threw: <message> };
// { slept: <ms> } for a sleep.
//
// Answers { answers: [ ... ], kept: { <name>: <value> }, user: ctx.user() }.

const json = (value, status = 200) =>
  new Response(JSON.stringify(value), {
    status,
    headers: { "content-type": "application/json" },
  });

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

const message = (e) => String((e && e.message) || e);

function substitute(value, kept) {
  if (Array.isArray(value)) return value.map((v) => substitute(v, kept));
  if (value && typeof value === "object") {
    const keys = Object.keys(value);
    if (keys.length === 1 && keys[0] === "$ref") {
      return Object.prototype.hasOwnProperty.call(kept, value.$ref) ? kept[value.$ref] : null;
    }
    const out = {};
    for (const key of keys) out[key] = substitute(value[key], kept);
    return out;
  }
  return value;
}

function invoke(operation, args) {
  try {
    return Promise.resolve(env.VM.invoke(operation, args)).then(
      (answer) => answer,
      (e) => ({ threw: message(e) }),
    );
  } catch (e) {
    return Promise.resolve({ threw: message(e) });
  }
}

async function run(step, kept) {
  if (step.sleep !== undefined) {
    await sleep(Number(step.sleep));
    return { slept: Number(step.sleep) };
  }
  if (step.together !== undefined) {
    return await Promise.all(step.together.map((inner) => run(inner, kept)));
  }
  if (step.first !== undefined) {
    return await Promise.race(step.first.map((inner) => run(inner, kept)));
  }
  if (step.fire !== undefined) {
    run(step.fire, kept).catch(() => {});
    return { fired: true };
  }
  if (step.throw !== undefined) {
    throw new Error(String(step.throw));
  }
  if (step.oom !== undefined) {
    // One allocation of 1 GiB in one piece: the engine ends its process.
    return { length: new Array(2 ** 27).fill(0).length };
  }
  if (step.later !== undefined) {
    const steps = step.later.steps || [];
    const snapshot = Object.assign({}, kept);
    setTimeout(async () => {
      const answers = [];
      for (const s of steps) {
        try {
          answers.push(await run(s, snapshot));
        } catch (e) {
          answers.push({ threw: message(e) });
        }
      }
      console.log("LEFTOVER " + JSON.stringify(answers));
    }, Number(step.later.delayMs || 0));
    return { armed: true };
  }
  const args = substitute(step.args, kept);
  if (step.padParam !== undefined) args.params = ["a".repeat(Number(step.padParam))];
  const raw = await invoke(step.op, args);
  let answer = raw;
  if (step.summed && raw && raw.ok && Array.isArray(raw.ok.rows)) {
    let chars = 0;
    for (const row of raw.ok.rows) for (const cell of row) if (typeof cell === "string") chars += cell.length;
    const cell = raw.ok.rows[0] && typeof raw.ok.rows[0][0] === "string" ? raw.ok.rows[0][0] : "";
    answer = {
      ok: {
        rows: raw.ok.rows.length,
        chars,
        first: cell.length ? cell.charCodeAt(0) : null,
        last: cell.length ? cell.charCodeAt(cell.length - 1) : null,
      },
    };
  }
  if (step.save && answer && answer.ok && answer.ok.tx !== undefined) {
    kept[step.save] = answer.ok.tx;
  }
  if (step.saveRow && answer && answer.ok && Array.isArray(answer.ok.rows) && answer.ok.rows[0]) {
    kept[step.saveRow] = answer.ok.rows[0][0];
  }
  return answer;
}

globalThis.default = {
  async fetch(request, ctx) {
    const body = await request.json();
    if (body.returnImmediately) {
      const response = new Response("host call settled");
      const [step] = body.steps;
      try {
        await env.VM.invoke(step.op, step.args);
      } catch (_) {
        // A rejected call also gives the handler a chance to return.
      }
      return response;
    }
    const kept = {};
    const answers = [];
    for (const step of body.steps || []) {
      answers.push(await run(step, kept));
    }
    return json({ answers, kept, user: ctx.user() });
  },
};
