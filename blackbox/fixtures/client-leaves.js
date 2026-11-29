// An Application that runs the steps a test scripts, one after another, so
// that a test can have a client go away in the middle of them
// (blackbox/tests/client_leaves.rs; CONTRACT.md, "What an Application is
// handed": a client that goes away does not end the code).
//
// POST / with JSON { "steps": [ <step>, ... ] }:
//
//   { "print": "<text>" }       console.log(<text>)
//   { "sleep": <ms> }           wait on a timer
//   { "op": "<operation>", "args": { ... }, "save": "<name>" }
//                               env.VM.invoke(<operation>, <args>), with every
//                               { "$ref": "<name>" } in the arguments replaced
//                               by the transaction id kept under that name;
//                               `save` keeps answer.ok.tx
//
// Answers { answers: [ <what each step resolved to> ] }.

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
    if (keys.length === 1 && keys[0] === "$ref") return kept[value.$ref] ?? null;
    const out = {};
    for (const key of keys) out[key] = substitute(value[key], kept);
    return out;
  }
  return value;
}

globalThis.default = {
  async fetch(request) {
    const body = await request.json();
    const kept = {};
    const answers = [];
    for (const step of body.steps || []) {
      if (step.print !== undefined) {
        console.log(String(step.print));
        answers.push({ printed: true });
      } else if (step.sleep !== undefined) {
        await sleep(Number(step.sleep));
        answers.push({ slept: Number(step.sleep) });
      } else {
        let answer;
        try {
          answer = await env.VM.invoke(step.op, substitute(step.args, kept));
        } catch (e) {
          answer = { threw: message(e) };
        }
        if (step.save && answer && answer.ok && answer.ok.tx !== undefined) {
          kept[step.save] = answer.ok.tx;
        }
        answers.push(answer);
      }
    }
    return json({ answers });
  },
};
