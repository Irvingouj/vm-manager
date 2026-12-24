// node npm_tool_install.mjs OUTPUT EXPECTED_VERSION [PG_BIN MODULES]
import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { once } from "node:events";
import {
  createReadStream, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync,
} from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { promisify } from "node:util";

const [, , directory, version, pgBin, modules] = process.argv;
assert.ok(directory && version && [4, 6].includes(process.argv.length),
  "usage: node npm_tool_install.mjs OUTPUT EXPECTED_VERSION [PG_BIN MODULES]");
const output = resolve(directory);
const targets = new Map([
  ["tool-linux-x64", { os: ["linux"], cpu: ["x64"], libc: ["glibc"] }],
  ["tool-darwin-arm64", { os: ["darwin"], cpu: ["arm64"] }],
  ["tool-win32-x64", { os: ["win32"], cpu: ["x64"] }],
]);
const host = `tool-${process.platform}-${process.arch}`;
assert.ok(targets.has(host), `unsupported target: ${host}`);
const windows = process.platform === "win32";
const run = promisify(execFile);
const npm = windows
  ? [process.execPath, join(dirname(process.execPath), "node_modules/npm/bin/npm-cli.js")]
  : ["npm"];

const archives = [];
const registry = createServer((request, response) => {
  const path = decodeURIComponent(request.url);
  const target = path.slice("/@vibe-local/".length);
  if (request.headers.authorization || request.method !== "GET") {
    response.writeHead(403).end();
  } else if (path.startsWith("/@vibe-local/") && targets.has(target)) {
    const name = `@vibe-local/${target}`;
    const dist = { tarball: `http://127.0.0.1:${registry.address().port}/${target}.tgz` };
    response.setHeader("content-type", "application/json");
    response.end(JSON.stringify({
      name, "dist-tags": { latest: version },
      versions: { [version]: { name, version, ...targets.get(target), dist } },
    }));
  } else {
    archives.push(path);
    if (path !== `/${host}.tgz`) return response.writeHead(404).end("{}");
    const stream = createReadStream(join(output, "native.tgz"));
    response.on("close", () => stream.destroy());
    stream.on("error", () => response.destroy()).pipe(response);
  }
});

async function checkLocalLoop(install, env) {
  const script = resolve(import.meta.dirname, "../../scripts/npm-tool/local-loop.mjs");
  const scratch = join(env.HOME, "scratch");
  mkdirSync(scratch);
  const trial = { ...env, TMPDIR: scratch, TEMP: scratch, TMP: scratch };
  if (process.env.VIBE_TEST_NODE_ONLY_PATH !== undefined) {
    trial.VIBE_TEST_NODE_ONLY_PATH = process.env.VIBE_TEST_NODE_ONLY_PATH;
  }
  const invoke = (bin, deps, timeout) => run(process.execPath, [script, install, bin, deps], {
    cwd: env.HOME, env: trial, timeout, killSignal: "SIGKILL",
  });
  async function missing(bin, deps, diagnostic) {
    await assert.rejects(invoke(bin, deps, 40000), error => {
      assert.ok(Number.isInteger(error.code) && error.code !== 0, error.message);
      assert.match(error.stderr, diagnostic);
      return true;
    });
    assert.deepEqual(readdirSync(scratch), [], "scratch left after failed prerequisite");
  }
  await missing(join(env.HOME, "missing-postgres"), resolve(modules), /postgres|pg_bin|initdb|pg_ctl/i);

  // Trace only known command names and fixed trial paths at npm's Linux entry
  // point. Keep all other arguments, environment values and request data private.
  const trace = join(env.HOME, "calls");
  const shim = join(install, "node_modules/.bin/vibe");
  if (process.platform === "linux") {
    const preload = join(env.HOME, "observe.cjs");
    writeFileSync(preload, `
      if (process.argv[1] === ${JSON.stringify(shim)}) {
        const expectedPath = ${JSON.stringify(process.env.VIBE_TEST_NODE_ONLY_PATH)};
        if (expectedPath !== undefined && process.env.PATH !== expectedPath) {
          require("node:fs").appendFileSync(${JSON.stringify(trace)}, "path-mismatch\\n");
          throw new Error("installed command must have exactly the Node-only PATH");
        }
        const [, , command, ...args] = process.argv;
        const label = ["new", "request", "local"].includes(command) ? command : "unknown";
        const paths = command === "request"
          ? args.filter(arg => ["/busy", "/wait", "/healthy"].includes(arg))
          : [];
        require("node:fs").appendFileSync(${JSON.stringify(trace)}, [label, ...paths].join(" ") + "\\n");
      }
    `);
    trial.NODE_OPTIONS = `--require=${JSON.stringify(preload)}`;
  }
  await missing(resolve(pgBin), join(env.HOME, "missing-modules"), /modules|dependenc|typescript|drizzle/i);
  if (process.platform === "linux") {
    assert.equal(readFileSync(trace, "utf8"), "new\n", "missing dependencies after project creation");
    writeFileSync(trace, "");
  }
  // Allow five minutes for all eight installed commands and cleanup.
  await invoke(resolve(pgBin), resolve(modules), 300000);
  assert.deepEqual(readdirSync(scratch), [], "scratch left after local loop");
  if (process.platform === "linux") {
    assert.deepEqual(readFileSync(trace, "utf8").trim().split("\n"),
      ["new", "request", "request", "local", "request",
        "request /busy", "request /wait", "request /healthy"]);
  }
}

async function installWrapperAlone(home) {
  const cwd = join(home, "seconde équipe");
  mkdirSync(cwd);
  writeFileSync(join(cwd, "package.json"), JSON.stringify({
    private: true, scripts: { smoke: "vibe --version" },
  }));
  const env = {
    PATH: process.env.PATH, HOME: home, TMPDIR: home, TEMP: home, TMP: home,
    npm_config_userconfig: join(home, "user.npmrc"),
    npm_config_globalconfig: join(home, "global.npmrc"),
    npm_config_cache: join(home, "cache"),
    npm_config_registry: `http://127.0.0.1:${registry.address().port}/`,
    npm_config_update_notifier: "false", npm_config_ignore_scripts: "true",
  };
  if (process.env.VIBE_BLACKBOX_LOCAL_RUN) {
    env.VIBE_BLACKBOX_LOCAL_RUN = process.env.VIBE_BLACKBOX_LOCAL_RUN;
  }
  if (windows) Object.assign(env, {
    SystemRoot: process.env.SystemRoot, ComSpec: process.env.ComSpec,
    PATHEXT: process.env.PATHEXT, USERPROFILE: home, APPDATA: home, LOCALAPPDATA: home,
  });
  const options = { cwd, env, timeout: 90000, killSignal: "SIGKILL" };
  await run(npm[0], [
    ...npm.slice(1), "install", "--ignore-scripts", "--no-audit", "--no-fund",
    "--fetch-retries=0", join(output, "tool.tgz"),
  ], options);
  assert.deepEqual(archives, [`/${host}.tgz`]);
  const scope = join(cwd, "node_modules/@vibe-local");
  assert.deepEqual(readdirSync(scope).sort(), ["tool", host]);
  for (const target of ["tool", host]) {
    const pkg = JSON.parse(readFileSync(join(scope, target, "package.json"), "utf8"));
    assert.equal(pkg.name, `@vibe-local/${target}`);
    assert.equal(pkg.version, version);
  }

  // npm runs the fixed script through its Windows shim. No path or argument
  // from the caller is interpolated into shell text.
  env.npm_config_offline = "true";
  const [file, ...args] = windows
    ? [...npm, "run", "--silent", "smoke"]
    : [join(cwd, "node_modules/.bin/vibe"), "--version"];
  const { stdout } = await run(file, args, { ...options, timeout: 10000 });
  assert.equal(stdout.split(/\r?\n/)[0], `vibe ${version}`);
  if (pgBin) await checkLocalLoop(cwd, env);
}

const home = mkdtempSync(join(tmpdir(), "npm-tool-"));
try {
  registry.listen(0, "127.0.0.1");
  await once(registry, "listening", { signal: AbortSignal.timeout(5000) });
  await installWrapperAlone(home);
} finally {
  registry.close();
  registry.closeAllConnections();
  rmSync(home, { recursive: true, force: true, maxRetries: 3 });
}
