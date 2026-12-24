import { execFileSync } from "node:child_process";
import {
  chmodSync, copyFileSync, mkdirSync, mkdtempSync, readFileSync, renameSync,
  rmSync, statSync, writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { host, nativeName, targets } from "./target.mjs";

function toolVersion() {
  const cargo = readFileSync(new URL("../../crates/vibe/Cargo.toml", import.meta.url), "utf8");
  const version = /^version = "([^"]+)"$/m.exec(cargo)?.[1];
  if (!version) throw new Error("cannot read vibe package version");
  return version;
}

function isolatedEnvironment(home) {
  const env = {
    PATH: process.env.PATH,
    HOME: home, USERPROFILE: home, TMPDIR: home, TMP: home, TEMP: home,
    npm_config_userconfig: join(home, "user.npmrc"),
    npm_config_globalconfig: join(home, "global.npmrc"),
    npm_config_cache: join(home, "cache"),
    npm_config_offline: "true",
    npm_config_ignore_scripts: "true",
    npm_config_update_notifier: "false",
  };
  if (process.platform === "win32") {
    env.SystemRoot = process.env.SystemRoot;
    env.APPDATA = env.LOCALAPPDATA = home;
  }
  return env;
}

function run(file, args, cwd, env) {
  return execFileSync(file, args, {
    env, cwd, encoding: "utf8", timeout: 30000, killSignal: "SIGKILL",
    maxBuffer: 1024 * 1024, stdio: ["ignore", "pipe", "pipe"],
  });
}

function pack(directory, manifest, destination, env) {
  writeFileSync(join(directory, "package.json"), JSON.stringify(manifest));
  // npm.cmd needs a shell. Invoke the CLI bundled with Windows Node directly.
  const args = ["pack", "--silent", "--offline", "--ignore-scripts"];
  if (process.platform === "win32") {
    const cli = join(dirname(process.execPath), "node_modules/npm/bin/npm-cli.js");
    run(process.execPath, [cli, ...args], directory, env);
  } else {
    run("npm", args, directory, env);
  }
  const stem = manifest.name.slice(1).replace("/", "-");
  renameSync(join(directory, `${stem}-${manifest.version}.tgz`), destination);
}

function build(input, home, output) {
  const { name, program, constraints } = host();
  const version = toolVersion();
  const env = isolatedEnvironment(home);
  const native = join(home, "native");
  mkdirSync(native);
  for (const file of [program, "LICENSE", "THIRD-PARTY-LICENSES"]) {
    const source = join(input, file);
    if (!statSync(source).isFile()) throw new Error(`missing file: ${file}`);
    copyFileSync(source, join(native, file));
  }
  const banner = run(join(native, program), ["--version"], home, env);
  if (banner.split(/\r?\n/, 1)[0] !== `vibe ${version}`) {
    throw new Error(`wrong native version: expected vibe ${version}`);
  }

  const wrapper = join(home, "tool");
  mkdirSync(wrapper);
  for (const file of ["vibe.mjs", "target.mjs"]) {
    copyFileSync(new URL(file, import.meta.url), join(wrapper, file));
  }
  chmodSync(join(wrapper, "vibe.mjs"), 0o755);
  const optionalDependencies = Object.fromEntries(targets.map(t => [nativeName(t), version]));
  pack(wrapper, {
    name: "@vibe-local/tool", version, private: true,
    engines: { node: "^22.15.0 || >=23.11.0" },
    bin: { vibe: "vibe.mjs" }, optionalDependencies,
  }, join(home, "tool.tgz"), env);
  pack(native, { name, version, private: true, ...constraints }, join(home, "native.tgz"), env);

  mkdirSync(output);
  try {
    for (const file of ["tool.tgz", "native.tgz"]) {
      copyFileSync(join(home, file), join(output, file));
    }
  } catch (error) {
    rmSync(output, { recursive: true, force: true });
    throw error;
  }
}

try {
  if (process.argv.length !== 4) throw new Error("usage: node pack.mjs INPUT OUTPUT");
  const home = mkdtempSync(join(tmpdir(), "vibe-pack-"));
  try {
    build(resolve(process.argv[2]), home, resolve(process.argv[3]));
  } finally {
    rmSync(home, { recursive: true, force: true });
  }
} catch (error) {
  console.error(`pack: ${error.message}`);
  process.exitCode = 1;
}
