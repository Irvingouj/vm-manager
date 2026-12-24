import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import { once } from "node:events";
import {
  copyFileSync, existsSync, mkdirSync, readdirSync, readFileSync, renameSync,
  statSync, symlinkSync, unlinkSync, watch, writeFileSync,
} from "node:fs";
import { delimiter, dirname, join, resolve } from "node:path";
import { setTimeout as delay } from "node:timers/promises";

const nodeRange = "^22.15.0 || >=23.11.0";
if (typeof process.execve !== "function") {
  console.error(`npm_tool: Node.js ${process.version} lacks process.execve. ` +
    `Put Node.js ${nodeRange} and npm first on PATH for the installed launcher test.`);
  process.exit(1);
}

const [, , pack, binary, version, modulesDir] = process.argv;
const input = resolve("native entrée");
const output = resolve("packed tools");
const project = resolve("équipe locale");
const modules = join(project, "node_modules");
const command = join(modules, ".bin/vibe");
const host = "@vibe-local/tool-linux-x64";
const native = join(modules, host);

function run(file, args, options = {}) {
  const result = spawnSync(file, args, {
    encoding: "utf8", timeout: 90000, killSignal: "SIGKILL", ...options,
  });
  assert.ifError(result.error);
  assert.equal(result.signal, null, `${file}: ${result.signal}`);
  return result;
}

function success(file, args, options) {
  const result = run(file, args, options);
  assert.equal(result.status, 0, `${file}: ${result.stdout}\n${result.stderr}`);
  return result.stdout;
}

function executable(path, source, interpreter = "/usr/bin/env node") {
  writeFileSync(path, `#!${interpreter}\n${source}`, { mode: 0o755 });
}

const banner = success(binary, ["--version"]);
assert.equal(banner.split("\n")[0], `vibe ${version}`);
mkdirSync(input);
copyFileSync(binary, join(input, "vibe"));
for (const name of ["LICENSE", "THIRD-PARTY-LICENSES", "unrelated"]) {
  writeFileSync(join(input, name), `fixture: ${name}`);
}
success(process.execPath, [pack, input, output]);

function refused(label) {
  const destination = resolve(label);
  const result = run(process.execPath, [pack, input, destination]);
  assert.notEqual(result.status, 0, label);
  assert.ok(result.stderr.trim(), label);
  if (existsSync(destination)) {
    assert.deepEqual(readdirSync(destination, { recursive: true }).filter(
      name => name.endsWith(".tgz"),
    ), []);
  }
}

renameSync(join(input, "vibe"), "original");
refused("missing program");
const probe = join(input, "vibe");
const correct = `console.log("vibe ${version}")`;
executable(probe, `console.log("vibe 999.999.999"); ${correct}`);
refused("wrong first line");
executable(probe, `${correct}; process.exitCode = 7`);
refused("failed probe");
executable(probe, correct);
for (const name of ["LICENSE", "THIRD-PARTY-LICENSES"]) {
  renameSync(join(input, name), name);
  refused(`missing ${name}`);
  renameSync(name, join(input, name));
}

mkdirSync(project);
writeFileSync(join(project, "package.json"), '{"private":true}');
success("npm", [
  "install", "--offline", "--ignore-scripts", "--no-audit", "--no-fund",
  join(output, "tool.tgz"), join(output, "native.tgz"),
], { cwd: project });

function manifest(name) {
  const pkg = JSON.parse(readFileSync(join(modules, name, "package.json"), "utf8"));
  assert.equal(pkg.name, name);
  assert.equal(pkg.version, version);
  assert.equal(pkg.private, true);
  for (const hook of ["preinstall", "install", "postinstall"]) {
    assert.equal(pkg.scripts?.[hook], undefined);
  }
  return pkg;
}

const wrapper = manifest("@vibe-local/tool");
assert.equal(wrapper.engines?.node, nodeRange);
assert.deepEqual(wrapper.optionalDependencies, {
  [host]: version,
  "@vibe-local/tool-darwin-arm64": version,
  "@vibe-local/tool-win32-x64": version,
});
const pkg = manifest(host);
assert.equal(pkg.engines, undefined);
assert.deepEqual(pkg.os, ["linux"]);
assert.deepEqual(pkg.cpu, ["x64"]);
assert.deepEqual(pkg.libc, ["glibc"]);
const files = readdirSync(native, { recursive: true });
assert.ok(!files.some(file => file.endsWith("unrelated")));
for (const name of ["LICENSE", "THIRD-PARTY-LICENSES"]) {
  const file = files.find(file => file === name || file.endsWith(`/${name}`));
  assert.ok(file, name);
  assert.equal(readFileSync(join(native, file), "utf8"), `fixture: ${name}`);
}
assert.equal(success(command, ["--version"], { cwd: project }), banner);

const program = files.find(file => statSync(join(native, file)).size === statSync(binary).size);
assert.ok(program, "native package contains the tool");
const marker = join(project, "native-called");
const args = ["", "--", "two words", "é", "'quoted'", "$HOME", "*", "; exit 1"];

// Linux resolves the stand-in's short interpreter from the project cwd.
// This works without PATH even when Node's path contains spaces or is long.
symlinkSync(process.execPath, join(project, ".probe-node"));

// Check forwarding before the longer trial needs the inherited environment.
installStandIn();
const probeEnv = {
  ...process.env,
  VIBE_PROBE_UNICODE: "équipe 東京",
  VIBE_PROBE_EMPTY: "",
  VIBE_PROBE_EQUALS: "one=two=three",
};
delete probeEnv.VIBE_PROBE_ABSENT;
const result = run(command, args, { cwd: project, input: "stdin\n", env: probeEnv });
assert.equal(result.status, 37, result.stderr);
assert.equal(result.stderr, "native stderr\n");
const [cwd, argv, stdin, inherited] = JSON.parse(result.stdout);
assert.deepEqual([cwd, argv, stdin], [project, args, "stdin\n"]);
assert.deepEqual(inherited, {
  unicode: probeEnv.VIBE_PROBE_UNICODE,
  empty: probeEnv.VIBE_PROBE_EMPTY,
  equals: probeEnv.VIBE_PROBE_EQUALS,
  absent: true,
}, "installed vibe must preserve the native environment");
assert.equal(readFileSync(marker, "utf8"), "called");
unlinkSync(marker);

// A launcher that drops the environment must still reach the probe.
const emptyEnv = run(join(native, program), args, { cwd: project, env: {}, input: "stdin\n" });
assert.equal(emptyEnv.status, 37, emptyEnv.stderr);
assert.equal(emptyEnv.stderr, "native stderr\n");
assert.deepEqual(JSON.parse(emptyEnv.stdout), [project, args, "stdin\n", { absent: true }]);
assert.equal(readFileSync(marker, "utf8"), "called");
unlinkSync(marker);
renameSync("installed", join(native, program));

success(process.execPath, [
  join(import.meta.dirname, "npm_tool_install.mjs"), output, version,
  process.env.VIBE_LOCAL_POSTGRES_BIN, modulesDir,
], { timeout: 510000 });

async function interrupt(mode, signal, postgres) {
  // Only cleanup targets the private process group. The test itself signals
  // the launcher alone, with stdin held open so EOF cannot end the command.
  const args = postgres ? ["dev", "--json", "--project", resolve("probe-app")] : [mode];
  const marker = postgres && join(postgres, "ready");
  const watcher = postgres && watch(postgres);
  const probeReady = watcher && new Promise((resolve, reject) => {
    watcher.on("error", reject);
    watcher.on("change", () => {
      if (existsSync(marker)) resolve(readFileSync(marker, "utf8"));
    });
  });
  const child = spawn(command, args, {
    cwd: project, detached: true, stdio: "pipe",
    env: postgres ? { ...process.env, VIBE_LOCAL_POSTGRES_BIN: postgres } : process.env,
  });
  const deadline = AbortSignal.timeout(10000);
  const exited = once(child, "exit");
  const done = exited.then(([code, cause]) => ({ code, cause }));
  child.stderr.pipe(process.stderr, { end: false });
  child.stdin.on("error", () => {}); // An early exit is reported below.
  try {
    let text = "";
    const ready = new Promise((resolve, reject) => {
      child.stdout.setEncoding("utf8").on("data", chunk => {
        if (text.length > 65536 || text.includes("\n")) return;
        text += chunk;
        if (text.length > 65536) reject(new Error("oversized readiness reply"));
        if (text.includes("\n")) resolve(text.split("\n")[0]);
      });
    });
    if (mode === "mcp") {
      child.stdin.write(JSON.stringify({
        jsonrpc: "2.0", id: 1, method: "initialize",
        params: {
          protocolVersion: "2025-11-25", capabilities: {},
          clientInfo: { name: "blackbox", version: "1" },
        },
      }) + "\n");
    }
    const timeout = once(deadline, "abort").then(() => {
      throw new Error(`${mode} timed out testing ${signal}`);
    });
    const line = await Promise.race([probeReady ?? ready, done, timeout]);
    assert.equal(typeof line, "string", `${mode} exited before readiness: ${text}`);
    if (postgres) {
      assert.match(line, /^[1-9]\d*$/);
    } else if (mode === "mcp") {
      assert.equal(JSON.parse(line).result.protocolVersion, "2025-11-25");
    } else {
      assert.equal(line, "dev ready");
    }
    assert.ok(child.kill(signal));
    const result = await Promise.race([done, timeout]);
    if (postgres || mode === "mcp") {
      assert.deepEqual(result, { code: 0, cause: null }, text);
    } else {
      assert.deepEqual(result, { code: null, cause: signal });
    }
    assert.throws(() => process.kill(-child.pid, 0), { code: "ESRCH" },
      `${mode}: native process survived ${signal}`);
    if (postgres) {
      // The probe's separate process group can finish exiting after dev.
      const until = performance.now() + 1000;
      while (existsSync(`/proc/${line}`)) {
        const remaining = until - performance.now();
        assert.ok(remaining > 0, `postgres probe PID ${line} still present 1s after dev exited on ${signal}`);
        await delay(Math.min(20, remaining));
      }
    }
  } finally {
    watcher?.close();
    if (child.pid) {
      try {
        process.kill(-child.pid, "SIGKILL");
      } catch (error) {
        if (error.code !== "ESRCH") throw error;
      }
    }
    child.stdin.destroy();
    child.stdout.destroy();
    child.stderr.destroy();
    child.unref();
  }
}

for (const signal of ["SIGINT", "SIGTERM"]) await interrupt("mcp", signal);

// Stop the real tool during startup, before it needs a database.
// Even if the tool forgets the probe, its own timer limits its lifetime.
success(command, ["new", "probe-app"]);
// Satisfy the startup check with the project's own bundled SDK, offline.
const sdk = "probe-app/node_modules/@vm/sdk";
mkdirSync(sdk, { recursive: true });
const archive = readdirSync("probe-app", { recursive: true }).find(file => file.endsWith(".tgz"));
assert.ok(archive, "new project has a bundled SDK");
success("tar", ["-xzf", join("probe-app", archive), "--strip-components=1", "-C", sdk]);
// These placeholders support package discovery only, never a build.
const starter = JSON.parse(readFileSync("probe-app/package.json", "utf8"));
for (const [name, files] of Object.entries({
  typescript: ["lib/typescript.js", "bin/tsc", "lib/tsc.js", "lib/_tsc.js", "lib/lib.d.ts"],
  "drizzle-kit": ["index.js", "bin.cjs"],
})) {
  const dir = join("probe-app/node_modules", name);
  mkdirSync(dir, { recursive: true });
  const version = starter.devDependencies?.[name] ?? starter.dependencies?.[name];
  const bin = name === "typescript" ? { tsc: "./bin/tsc" } : { "drizzle-kit": "./bin.cjs" };
  writeFileSync(join(dir, "package.json"), JSON.stringify({ name, version, main: files[0], bin }));
  for (const file of files) {
    mkdirSync(dirname(join(dir, file)), { recursive: true });
    executable(join(dir, file), `module.exports = { version: ${JSON.stringify(version)} };`);
  }
}
for (const signal of ["SIGINT", "SIGTERM"]) {
  const postgres = resolve(`postgres-${signal}`);
  mkdirSync(postgres);
  for (const name of ["initdb", "pg_ctl"]) executable(join(postgres, name), "process.exitCode = 9");
  executable(join(postgres, "postgres"), `
    if (process.argv[2] !== "--version") process.exit(9);
    const fs = process.getBuiltinModule("fs");
    fs.writeFileSync(__dirname + "/pid", String(process.pid));
    fs.renameSync(__dirname + "/pid", __dirname + "/ready");
    setTimeout(() => process.exit(9), 12000);
  `);
  await interrupt("dev", signal, postgres);
}

// Replace only the installed copy so argument boundaries and both streams
// are observable even for arguments the real tool would reject.
function installStandIn() {
  renameSync(join(native, program), "installed");
  executable(join(native, program), `
  process.getBuiltinModule("fs").writeFileSync(${JSON.stringify(marker)}, "called");
  if (process.argv[2] === "dev") {
    process.stdin.resume();
    console.log("dev ready");
  } else {
    const { readFileSync } = process.getBuiltinModule("fs");
    console.log(JSON.stringify([process.cwd(), process.argv.slice(2), readFileSync(0, "utf8"), {
      unicode: process.env.VIBE_PROBE_UNICODE,
      empty: process.env.VIBE_PROBE_EMPTY,
      equals: process.env.VIBE_PROBE_EQUALS,
      absent: !Object.hasOwn(process.env, "VIBE_PROBE_ABSENT"),
    }]));
    console.error("native stderr");
    process.exitCode = 37;
  }
`, "./.probe-node");
}

installStandIn();
const fallback = join(project, "fallback");
executable(join(project, "vibe"),
  `process.getBuiltinModule("fs").writeFileSync(${JSON.stringify(fallback)}, "called")`);
const env = { ...process.env, PATH: project + delimiter + process.env.PATH };
writeFileSync(join(project, "no-execve.cjs"),
  `Object.defineProperty(process, "execve", { value: undefined })`);
const missingApi = run(command, args, {
  cwd: project, input: "stdin\n",
  env: { ...env, NODE_OPTIONS: "--require=./no-execve.cjs" },
});
assert.ok(!existsSync(marker), "ran native tool without process.execve");
assert.ok(!existsSync(fallback), "ran global vibe without process.execve");
assert.equal(missingApi.status, 1, missingApi.stderr);
assert.equal(missingApi.stdout, "");
assert.equal(missingApi.stderr, `vibe: Node.js ${nodeRange} with process.execve is required on POSIX\n`);

for (const signal of ["SIGINT", "SIGTERM"]) {
  await interrupt("dev", signal);
  assert.equal(readFileSync(marker, "utf8"), "called");
  unlinkSync(marker);
}

function unavailable(reason, environment = env) {
  const result = run(command, [], { cwd: project, env: environment });
  assert.ok(!existsSync(marker), "ran native tool");
  assert.ok(!existsSync(fallback), "ran global vibe");
  assert.notEqual(result.status, 0);
  assert.notEqual(result.status, 37, "ran incompatible tool");
  assert.match(result.stderr, reason);
}

writeFileSync(join(project, "unsupported.cjs"), `Object.defineProperty(process, "arch", {value:"s390x"})`);
unavailable(/unsupported|s390x/i, { ...env, NODE_OPTIONS: "--require=./unsupported.cjs" });
const nativeManifest = join(native, "package.json");
renameSync(nativeManifest, "installed-manifest");
writeFileSync(nativeManifest, JSON.stringify({ ...pkg, version: "999.999.999" }));
unavailable(/version|mismatch|999\.999\.999/i);
renameSync(native, "removed");
unavailable(/missing|not (found|installed)|cannot find|tool-linux-x64/i);

// Leave the original offline installation for the rig's subsequent commands.
renameSync("removed", native);
renameSync("installed-manifest", nativeManifest);
renameSync("installed", join(native, program));
