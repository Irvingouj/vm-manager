import { spawnSync } from "node:child_process";
import {
  accessSync, constants, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, symlinkSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

const windows = process.platform === "win32";

function check(ok, message) {
  if (!ok) throw new Error(message);
}

function environment(home, pgBin) {
  const env = {
    PATH: process.env.PATH, HOME: home, TMPDIR: home, TEMP: home, TMP: home,
    VIBE_LOCAL_POSTGRES_BIN: pgBin, npm_config_offline: "true", npm_config_ignore_scripts: "true",
  };
  for (const key of ["NODE_OPTIONS", "VIBE_BLACKBOX_LOCAL_RUN"]) {
    if (process.env[key]) env[key] = process.env[key];
  }
  if (windows) Object.assign(env, {
    SystemRoot: process.env.SystemRoot, ComSpec: process.env.ComSpec,
    PATHEXT: process.env.PATHEXT, USERPROFILE: home, APPDATA: home, LOCALAPPDATA: home,
  });
  return env;
}

function run(file, args, options, expected = 0) {
  const result = spawnSync(file, args, {
    ...options, encoding: "utf8", stdio: ["ignore", "pipe", "pipe"],
    timeout: 30000, killSignal: "SIGKILL", maxBuffer: 1024 * 1024,
  });
  // Never include the child streams in diagnostics.
  check(result.status === expected,
    `${file} ${args[0]} failed (${result.error?.code ?? result.signal ?? result.status})`);
  return result.stdout;
}

function dependencies(project, modules, options) {
  const pkg = JSON.parse(readFileSync(join(project, "package.json"), "utf8"));
  const local = join(project, "node_modules");
  const sdk = join(local, "@vm/sdk");
  mkdirSync(sdk, { recursive: true });
  const archive = pkg.dependencies["@vm/sdk"];
  check(archive.startsWith("file:"), "missing bundled SDK");
  run("tar", ["-xzf", join(project, archive.slice(5)), "-C", sdk, "--strip-components=1"], options);
  for (const name of ["drizzle-orm", "drizzle-kit", "typescript", "esbuild"]) {
    const source = join(modules, name);
    const installed = JSON.parse(readFileSync(join(source, "package.json"), "utf8"));
    const version = pkg.dependencies[name] ?? pkg.devDependencies[name];
    check(installed.version === version, `MODULES must contain ${name} ${version}`);
    symlinkSync(source, join(local, name), windows ? "junction" : "dir");
  }
}

function trial(home, install, pgBin, modules) {
  const options = { cwd: home, env: environment(home, pgBin) };
  const project = join(home, "starter");
  const data = join(project, ".vibe/local/postgres");
  const pg = name => join(pgBin, windows ? `${name}.exe` : name);
  for (const name of ["postgres", "initdb", "pg_ctl"]) accessSync(pg(name), constants.X_OK);
  check(/^postgres \(PostgreSQL\) 18\b/.test(run(pg("postgres"), ["--version"], options)),
    "PG_BIN must supply Postgres 18");
  const shim = join(install, "node_modules/.bin", windows ? "vibe.cmd" : "vibe");
  accessSync(shim, constants.X_OK);
  // cmd sees only a fixed relative path and literal arguments. Keep the
  // installed shim's relative path to its package intact through the junction.
  if (windows) symlinkSync(install, join(home, "installed"), "junction");
  function vibe(...args) {
    const stdout = windows
      ? run(process.env.ComSpec, ["/d", "/c", "installed\\node_modules\\.bin\\vibe.cmd", ...args], options)
      : run(shim, args, options);
    if (existsSync(data)) run(pg("pg_ctl"), ["status", "-D", data], options, 3);
    try {
      return JSON.parse(stdout);
    } catch {
      throw new Error(`invalid JSON from vibe ${args[0]}`);
    }
  }

  function cluster() {
    check(readFileSync(join(data, "PG_VERSION"), "utf8").trim() === "18", "expected Postgres 18");
    // The first eight bytes of Postgres 18's ControlFileData are the
    // system identifier assigned by initdb. Compare bytes across restarts.
    return readFileSync(join(data, "global/pg_control")).subarray(0, 8);
  }

  function request() {
    const reply = vibe("request", "/", "--as", "outsider", "--project", "starter", "--json");
    check(reply.status === 200 && reply.body?.includes("Hello, outsider."), "expected starter greeting");
    check(typeof reply.request_id === "string" && reply.request_id.length, "missing request ID");
    return reply.request_id;
  }

  try {
    vibe("new", "starter", "--json");
    dependencies(project, modules, options);
    const first = request();
    const original = cluster();
    check(request() !== first, "repeated request ID");
    check(cluster().equals(original), "database changed on restart");
    const reset = vibe("local", "reset", "--project", "starter", "--json");
    check(reset.reset === true, "local reset failed");
    const fresh = cluster();
    check(!fresh.equals(original), "reset kept the old database");
    request();
    check(cluster().equals(fresh), "request replaced the reset database");
  } finally {
    if (existsSync(join(data, "postmaster.pid"))) {
      run(pg("pg_ctl"), ["stop", "-D", data, "-m", "fast", "-w", "-t", "10"], options);
    }
  }
}

try {
  check(process.argv.length === 5, "usage: node local-loop.mjs INSTALL PG_BIN MODULES");
  const home = mkdtempSync(join(tmpdir(), "équipe locale-"));
  try {
    trial(home, ...process.argv.slice(2).map(path => resolve(path)));
  } finally {
    rmSync(home, { recursive: true, force: true, maxRetries: 3 });
  }
} catch (error) {
  console.error(`local loop: ${error.message}`);
  process.exitCode = 1;
}
