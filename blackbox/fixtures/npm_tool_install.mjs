// node npm_tool_install.mjs OUTPUT EXPECTED_VERSION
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

const [, , directory, version] = process.argv;
assert.ok(directory && version, "usage: node npm_tool_install.mjs OUTPUT EXPECTED_VERSION");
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
